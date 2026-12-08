import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import QuestionCard from "@/mobile/QuestionCard";
import { __resetDeliveryHoldMemoryForTests } from "@/mobile/questionDeliveryHold";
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
  // 【第十三轮 C2】投递 hold 持久化按 session+anchor：测试间必须隔离，
  // 否则前一用例遗留的 hold 会拦截后续提交。
  window.localStorage.clear();
  __resetDeliveryHoldMemoryForTests();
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
  it("状态刷新与动作后读取交错且最新读取失败时恢复题卡", async () => {
    let resolveRefresh!: (response: Response) => void;
    let resolveAnswer!: (response: Response) => void;
    const refresh = new Promise<Response>((resolve) => {
      resolveRefresh = resolve;
    });
    const answer = new Promise<Response>((resolve) => {
      resolveAnswer = resolve;
    });
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((_: RequestInfo | URL, init?: RequestInit) => {
        if (init?.method === "POST") return answer;
        gets++;
        if (gets === 1) return Promise.resolve(new Response(JSON.stringify(codexInfo(0, null))));
        if (gets === 2) return refresh;
        return Promise.reject(new Error("offline"));
      })
    );
    const session = { id: "failed-repull", agentType: "codex", status: "a" };
    const availability = vi.fn();
    const { rerender } = render(
      <QuestionCard session={session} onAvailabilityChange={availability} />
    );
    fireEvent.click(await screen.findByTestId("question-multi-advance"));
    rerender(
      <QuestionCard session={{ ...session, status: "b" }} onAvailabilityChange={availability} />
    );
    await act(async () =>
      resolveAnswer(new Response(JSON.stringify({ status: "key_sent", advanced: true })))
    );
    await flushAsync();
    await act(async () => resolveRefresh(new Response(JSON.stringify(codexInfo(1, null)))));
    await flushAsync();
    expect(screen.getByTestId("question-card")).toBeTruthy();
    expect(availability).toHaveBeenLastCalledWith(true);
    expect((screen.getByTestId("question-multi-advance") as HTMLButtonElement).disabled).toBe(
      false
    );
  });

  it("逐题操作后的 GET 不可用时关闭外层等待回答入口", async () => {
    question = codexInfo(0, null);
    const availability = vi.fn();
    render(
      <QuestionCard
        session={{ id: "repull-availability", agentType: "codex" }}
        onAvailabilityChange={availability}
      />
    );
    await screen.findByTestId("question-multi-current");
    expect(availability).toHaveBeenLastCalledWith(true);
    question = { available: false, questions: [] };
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    expect(availability).toHaveBeenLastCalledWith(false);
    expect(screen.queryByTestId("question-card")).toBeNull();
  });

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
      batchSupported: true,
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

  it("旧逐题 GET 晚于整卷刷新时不丢草稿和在途回执", async () => {
    let getCount = 0;
    let resolveOld!: (response: Response) => void;
    let resolveBatch!: (response: Response) => void;
    const oldGet = new Promise<Response>((resolve) => {
      resolveOld = resolve;
    });
    const batchPost = new Promise<Response>((resolve) => {
      resolveBatch = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn((url: RequestInfo | URL, init?: RequestInit) => {
        if (String(url).includes("submit-batch")) return batchPost;
        if (init?.method === "POST")
          return Promise.resolve(
            new Response(JSON.stringify({ status: "key_sent", advanced: true }))
          );
        getCount++;
        if (getCount === 1)
          return Promise.resolve(
            new Response(
              JSON.stringify({
                ...batchInfo("claude"),
                questionnaireAnchor: undefined,
                batchSupported: undefined,
                screenProbeAvailable: undefined,
              })
            )
          );
        if (getCount === 2) return oldGet;
        return Promise.resolve(new Response(JSON.stringify(batchInfo("claude"))));
      })
    );
    const session = { id: "late-old", agentType: "claude", status: "a" };
    const availability = vi.fn();
    const { rerender } = render(
      <QuestionCard session={session} onAvailabilityChange={availability} />
    );
    await screen.findByTestId("question-readonly-hint");
    rerender(
      <QuestionCard session={{ ...session, status: "b" }} onAvailabilityChange={availability} />
    );
    await flushAsync();
    rerender(
      <QuestionCard session={{ ...session, status: "c" }} onAvailabilityChange={availability} />
    );
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await act(async () =>
      resolveOld(new Response(JSON.stringify({ available: false, questions: [] })))
    );
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
    expect(availability).toHaveBeenLastCalledWith(true);
    await act(async () =>
      resolveBatch(
        new Response(
          JSON.stringify({
            status: "stopped",
            completedCount: 1,
            totalCount: 2,
            stoppedAtIndex: 1,
            reasonCode: "selection_unverified",
            screen: { heading: "在途回执" },
          })
        )
      )
    );
    expect(screen.getByTestId("question-batch-stopped").textContent).toContain("在途回执");
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
  });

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
      const sent = JSON.parse(String(init?.body));
      // attemptId 为宿主原子认领凭据（每次提交唯一），其余字段精确对位。
      expect(typeof sent.attemptId).toBe("string");
      expect(sent.attemptId.length).toBeGreaterThan(0);
      delete sent.attemptId;
      expect(sent).toEqual({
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

  it("Minor 1：batchFreeTextSupported=false（OpenCode/macOS）→ 批量卡不渲染输入框，改提示终端作答", async () => {
    const info = { ...batchInfo("opencode"), batchFreeTextSupported: false };
    const fetchMock = installBatchFetch(info);
    render(<QuestionCard session={{ id: "batch-notxt", agentType: "opencode" }} />);
    await screen.findByTestId("question-multi-current");
    // 第一题多选/单选均不给输入框；终端作答提示可见
    expect(screen.queryByTestId("question-multi-freetext-input")).toBeNull();
    expect(screen.getByTestId("question-multi-freetext-terminal-hint").textContent).toContain(
      "请在终端作答"
    );
    // 切到下一题同样不给（能力位是整卷的）
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    expect(screen.queryByTestId("question-multi-freetext-input")).toBeNull();
    expect(screen.getByTestId("question-multi-freetext-terminal-hint")).toBeTruthy();
    // 选项点选照常可用（只降级自由文本面，不误伤整卡）
    fetchMock.mockClear();
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    await flushAsync();
    expect(fetchMock).not.toHaveBeenCalled();
    // 确认卡提交仍走一次整卷请求（无自由文本 → freeText 恒 null）
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    const body = JSON.parse(String(fetchMock.mock.calls[0][1]?.body));
    expect(body.answers.every((a: { freeText: string | null }) => a.freeText === null)).toBe(true);
  });

  it("Minor 1 对照：batchFreeTextSupported 缺省/true → 批量卡输入框维持既有行为", async () => {
    installBatchFetch(batchInfo("claude"));
    render(<QuestionCard session={{ id: "batch-freetext-ok", agentType: "claude" }} />);
    await screen.findByTestId("question-multi-current");
    expect(screen.getByTestId("question-multi-freetext-input")).toBeTruthy();
    expect(screen.queryByTestId("question-multi-freetext-terminal-hint")).toBeNull();
  });

  it("B4.7 填完草稿后屏读不可用时禁用提交和编辑", async () => {
    let info = batchInfo("opencode");
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify(info))
    );
    vi.stubGlobal("fetch", fetchMock);
    const session = { id: "no-screen", agentType: "opencode", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    type(multiInput(), "草稿");
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      false
    );
    info = { ...batchInfo("opencode", false), questionnaireAnchor: "", batchSupported: false };
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    expect(await screen.findByText("当前终端不支持屏读核验，请在终端中作答")).toBeTruthy();
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("草稿");
    fireEvent.click(screen.getByTestId("question-nav-prev"));
    expect((screen.getByTestId("question-multi-option-0") as HTMLButtonElement).disabled).toBe(
      true
    );
    expect(multiInput().disabled).toBe(true);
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
      screen: { heading: "终端独有状态", checked: [true, null, false], freeText: "终端独有文本" },
    });
    const { rerender } = render(<QuestionCard session={{ id: "stopped", status: "a" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await waitFor(() =>
      expect(screen.getByTestId("question-card").textContent).toMatch(/第\s*2\s*题/)
    );
    expect(screen.getByTestId("question-card").textContent).toMatch(/未核验|未翻转/);
    const stopped = screen.getByTestId("question-batch-stopped");
    expect(stopped.textContent).toContain("1 / 2");
    expect(stopped.textContent).toContain("终端独有状态");
    expect(stopped.textContent).toContain("终端独有文本");
    expect(stopped.textContent).toContain("✓ ? ○");
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    rerender(<QuestionCard session={{ id: "stopped", status: "b" }} />);
    await flushAsync();
    expect(screen.getByTestId("question-batch-stopped").textContent).toContain("终端独有状态");
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    expect(
      fetchMock.mock.calls.filter(([url]) => String(url).includes("/submit-batch"))
    ).toHaveLength(1);
  });

  it("Codex 真实会话仍走既有可作答路径而非批量提交", async () => {
    const fetchMock = installBatchFetch(batchInfo("codex"));
    render(<QuestionCard session={{ id: "codex-batch", agentType: "codex" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    await flushAsync();
    expect(
      fetchMock.mock.calls.some(([url]) => String(url).includes("/session-question/answer"))
    ).toBe(true);
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/submit-batch"))).toBe(false);
  });

  it.each(
    ["claude", "opencode", "kimi"].flatMap((tool) =>
      ["probe", "anchor", "batch"].map((missing) => [tool, missing] as const)
    )
  )("%s 缺少 %s 能力时只读且不逐题发键", async (tool, missing) => {
    const info: QuestionInfoView = batchInfo(tool);
    if (missing === "probe") delete info.screenProbeAvailable;
    else if (missing === "anchor") delete info.questionnaireAnchor;
    else delete info.batchSupported;
    question = info;
    render(<QuestionCard session={{ id: "legacy", agentType: tool }} />);
    await screen.findByTestId("question-readonly-hint");
    expect(screen.queryByTestId("question-multi-option-0")).toBeNull();
    await flushAsync();
    expect(answerBodies).toHaveLength(0);
  });

  it("单选和自由文本互斥，最终请求只包含最后选择", async () => {
    const mock = installBatchFetch(batchInfo("claude"));
    render(<QuestionCard session={{ id: "exclusive", agentType: "claude" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    type(multiInput(), "自定义");
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    const request = mock.mock.calls.find(([url]) => String(url).includes("submit-batch"));
    expect(JSON.parse(String(request?.[1]?.body)).answers[0]).toMatchObject({
      selectedIndex: null,
      freeText: "自定义",
    });
  });

  it("GET 暂时不可用和失败后恢复同卷草稿", async () => {
    let next: QuestionInfoView | null = batchInfo("claude");
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        if (next === null) throw new Error("offline");
        return new Response(JSON.stringify(next));
      })
    );
    const session = { id: "reload", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    next = { available: false, questions: [] };
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    next = null;
    rerender(<QuestionCard session={{ ...session, status: "c" }} />);
    await flushAsync();
    next = batchInfo("claude");
    rerender(<QuestionCard session={{ ...session, status: "d" }} />);
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
  });

  it.each(["unavailable", "empty-anchor", "changed-fingerprint", "same-anchor-changed"])(
    "%s 降级期间迟到回执和草稿保留，外层可用性按 GET 更新",
    async (scenario) => {
      let next: QuestionInfoView = batchInfo("claude");
      let resolvePost!: (response: Response) => void;
      const pending = new Promise<Response>((resolve) => {
        resolvePost = resolve;
      });
      vi.stubGlobal(
        "fetch",
        vi.fn((_url: RequestInfo | URL, init?: RequestInit) =>
          init?.method === "POST" ? pending : Promise.resolve(new Response(JSON.stringify(next)))
        )
      );
      const availability = vi.fn();
      const session = { id: "late", agentType: "claude", status: "a" };
      const { rerender } = render(
        <QuestionCard session={session} onAvailabilityChange={availability} />
      );
      fireEvent.click(await screen.findByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      if (scenario === "unavailable") next = { available: false, questions: [] };
      else if (scenario === "empty-anchor")
        next = { ...batchInfo("claude", false), questionnaireAnchor: "" };
      else
        next = {
          ...batchInfo("claude", scenario === "same-anchor-changed"),
          questionnaireAnchor: scenario === "same-anchor-changed" ? "q-anchor" : "",
          questions: [
            { ...batchInfo("claude").questions[0], question: "临时漂移" },
            batchInfo("claude").questions[1],
          ],
        };
      rerender(
        <QuestionCard session={{ ...session, status: "b" }} onAvailabilityChange={availability} />
      );
      await flushAsync();
      expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
        true
      );
      expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
      if (scenario === "unavailable") expect(availability).toHaveBeenLastCalledWith(false);
      await act(async () =>
        resolvePost(
          new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 1,
              totalCount: 2,
              stoppedAtIndex: 1,
              reasonCode: "selection_unverified",
              screen: { heading: "迟到回执" },
            })
          )
        )
      );
      expect(screen.getByTestId("question-batch-stopped").textContent).toContain("迟到回执");
      next = batchInfo("claude");
      rerender(
        <QuestionCard session={{ ...session, status: "c" }} onAvailabilityChange={availability} />
      );
      await flushAsync();
      expect(availability).toHaveBeenLastCalledWith(true);
      expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
      expect(screen.getByTestId("question-batch-stopped").textContent).toContain("迟到回执");
    }
  );

  it("仅有效不同锚点确认换卷并重置草稿", async () => {
    let next = batchInfo("claude");
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(JSON.stringify(next)))
    );
    const session = { id: "new-anchor", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    next = { ...batchInfo("claude"), questionId: "new", questionnaireAnchor: "new" };
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    expect(screen.getByTestId("question-multi-option-0").getAttribute("aria-pressed")).toBe(
      "false"
    );
  });

  it.each(["rejected", "unavailable"])("%s 回执保留草稿并正确限制提交", async (status) => {
    installBatchFetch(batchInfo("claude"), {
      status,
      completedCount: 0,
      totalCount: 2,
      stoppedAtIndex: null,
      reasonCode: "question_mismatch",
      // 【第十七轮 C1】服务端写前拒绝一律带结构化投递事实 definite；前端清除
      // hold 只认 deliveryStatus（不再靠 reason 白名单）。
      deliveryStatus: status === "rejected" ? "definitely_unsent" : null,
      screen: null,
    });
    render(<QuestionCard session={{ id: status, agentType: "claude" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      status === "unavailable"
    );
    expect(screen.getByTestId("question-card").textContent).toContain(
      status === "unavailable" ? "不支持屏读" : "题目与问卷不一致"
    );
  });

  it("延迟回执期间锁住提交和导航，双击只发一次且刷新不丢在途状态", async () => {
    let resolvePost!: (response: Response) => void;
    const pending = new Promise<Response>((resolve) => {
      resolvePost = resolve;
    });
    const fetchMock = vi.fn((_: RequestInfo | URL, init?: RequestInit) =>
      init?.method === "POST"
        ? pending
        : Promise.resolve(new Response(JSON.stringify(batchInfo("claude"))))
    );
    vi.stubGlobal("fetch", fetchMock);
    const session = { id: "pending", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    fireEvent.click(submit);
    fireEvent.click(submit);
    expect(submit.disabled).toBe(true);
    expect((screen.getByTestId("question-nav-prev") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByTestId("question-nav-prev"));
    expect(screen.queryByTestId("question-multi-option-0")).toBeNull();
    expect(screen.queryByTestId("question-multi-freetext-input")).toBeNull();
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    await act(async () =>
      resolvePost(
        new Response(
          JSON.stringify({
            status: "stopped",
            completedCount: 1,
            totalCount: 2,
            stoppedAtIndex: 1,
            reasonCode: "selection_unverified",
            screen: null,
          })
        )
      )
    );
    expect(screen.getByTestId("question-batch-stopped").textContent).toContain("选项状态未核验");
  });

  it("请求超时后保留草稿并要求核对", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn((_: RequestInfo | URL, init?: RequestInit) => {
        if (init?.method !== "POST")
          return Promise.resolve(new Response(JSON.stringify(batchInfo("claude"))));
        return new Promise<Response>((_resolve, reject) =>
          init.signal?.addEventListener("abort", () => reject(new Error("timeout")))
        );
      })
    );
    render(<QuestionCard session={{ id: "timeout", agentType: "claude" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    vi.useFakeTimers();
    try {
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      await act(async () => {
        // 客户端预算 195s（大于服务端 180s D20 总预算，留出权威回执窗口）。
        await vi.advanceTimersByTimeAsync(195_000);
      });
      expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
        true
      );
      expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
      expect(screen.getByTestId("question-card").textContent).toContain("提交结果可能未知");
    } finally {
      vi.useRealTimers();
    }
  });

  it("网络异常后必须确认核对才能再次提交", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_url, init) => {
        if (init?.method === "POST") {
          posts++;
          throw new Error("offline");
        }
        return new Response(JSON.stringify(batchInfo("claude")));
      })
    );
    render(<QuestionCard session={{ id: "unknown", agentType: "claude" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    expect(posts).toBe(1);
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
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
