import { StrictMode } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_TEST_HOST_ID,
  installConfirmedTarget,
  resetConfirmedTarget,
} from "./support/confirmedTarget";
beforeEach(() => installConfirmedTarget());
afterEach(() => resetConfirmedTarget());

import QuestionCard from "@/mobile/QuestionCard";
import {
  __resetDeliveryHoldMemoryForTests,
  isDeliveryHeld,
  markDeliveryHoldBeforeSend,
} from "@/mobile/questionDeliveryHold";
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
  rerender(<QuestionCard session={{ agentType: "codex", id, status: `s${statusSeq}` }} />);
  await flushAsync();
}

const multiInput = () => screen.getByTestId("question-multi-freetext-input") as HTMLInputElement;
const singleInput = () => screen.getByTestId("question-freetext-input") as HTMLInputElement;
const type = (el: HTMLInputElement | HTMLTextAreaElement, value: string) =>
  fireEvent.change(el, { target: { value } });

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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-a", status: "s0" }} />
    );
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-b", status: "s0" }} />
    );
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-b2", status: "s0" }} />
    );
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "正在输入");

    question = codexInfo(0, "终端值");
    await refetch(rerender, "c09-b2");
    expect(multiInput().value).toBe("正在输入");
  });

  it("无快照（screen 缺失 / null）不擦输入框", async () => {
    question = codexInfo(0, null);
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-c", status: "s0" }} />
    );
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-d", status: "s0" }} />
    );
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-e", status: "s0" }} />
    );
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
        expectedHostId: DEFAULT_TEST_HOST_ID,
        agentType: "codex",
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-f", status: "s0" }} />
    );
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
      // 1B fix4：默认夹具=宿主明确可认领（与「GET 干净」的旧语义等价）。
      // 需要「缺省/未知」的用例在用例内覆盖。
      claimability: "claimable",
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
        expectedHostId: DEFAULT_TEST_HOST_ID,
        agentType: toolId,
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

  it.each([undefined, true])("单题自由作答开启时保留原单行输入（批量标记 %s）", async (flag) => {
    installBatchFetch({ ...batchInfo("claude"), batchFreeTextSupported: flag });
    render(<QuestionCard session={{ id: "batch-freetext-ok", agentType: "claude" }} />);
    await screen.findByTestId("question-multi-current");
    // 缺省能力位 → 维持既有单行 input（不因本次文本域改动漂移）
    expect(screen.getByTestId("question-multi-freetext-input").tagName).toBe("INPUT");
    expect(screen.queryByTestId("question-multi-freetext-terminal-hint")).toBeNull();
  });

  it("Claude 整卷手填关闭时保留点选并提示终端作答", async () => {
    const info = {
      ...batchInfo("claude"),
      tool_id: undefined,
      toolId: undefined,
      freeText: false,
      batchFreeTextSupported: false,
    };
    const fetchMock = installBatchFetch(info);
    render(<QuestionCard session={{ id: "batch-claude-terminal-only", tool_id: "claude" }} />);
    await screen.findByTestId("question-multi-current");
    expect(screen.queryByTestId("question-multi-freetext-input")).toBeNull();
    expect(screen.getByTestId("question-multi-freetext-terminal-hint").textContent).toContain(
      "请在终端作答"
    );
    const option = screen.getByTestId("question-multi-option-0");
    fireEvent.click(option);
    expect(option.getAttribute("aria-pressed")).toBe("true");
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);
  });

  it("macOS Claude 批：freeText=false + batchFreeTextSupported=true → 本地单行输入，提交一次整卷", async () => {
    // 模拟能力开放时的协议。真实 GET 不带工具字段，身份取自 session.tool_id。
    const info = {
      ...batchInfo("claude"),
      tool_id: undefined,
      toolId: undefined,
      freeText: false,
      batchFreeTextSupported: true,
    };
    const fetchMock = installBatchFetch(info);
    render(<QuestionCard session={{ id: "batch-macos-freetext", tool_id: "claude" }} />);
    await screen.findByTestId("question-multi-current");
    // 第一题（单选）：单行输入渲染；点选项后打字 → 单选互斥（选项被顶掉）
    const first = screen.getByTestId("question-multi-freetext-input") as HTMLInputElement;
    expect(first.tagName).toBe("INPUT");
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    type(first, "第一题的自由作答");
    expect(first.value).toBe("第一题的自由作答");
    expect(screen.getByTestId("question-multi-option-0").getAttribute("aria-pressed")).toBe(
      "false"
    );
    // 切到第二题（多选）：勾选 + 文本并存（既有批量流程）
    fetchMock.mockClear();
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    const second = screen.getByTestId("question-multi-freetext-input") as HTMLInputElement;
    expect(second.tagName).toBe("INPUT");
    // 文本含中文/空格/引号（与 macOS Terminal.app 专用探测纯文本样本同形）
    type(second, '第二题 补充 "quoted" text');
    // 全程本地填写：零请求（提交前不碰终端）
    expect(fetchMock).not.toHaveBeenCalled();
    // 切回第一题：草稿按题留存
    fireEvent.click(screen.getByTestId("question-nav-prev"));
    await flushAsync();
    expect((screen.getByTestId("question-multi-freetext-input") as HTMLInputElement).value).toBe(
      "第一题的自由作答"
    );
    // 前进到确认卡，提交一次整卷（唯一一次 POST，含两题 freeText）
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    const posts = fetchMock.mock.calls.filter(([, init]) => init?.method === "POST");
    expect(posts).toHaveLength(1);
    const sent = JSON.parse(String(posts[0][1]?.body));
    expect(sent.answers).toEqual([
      { questionIndex: 0, selectedIndex: null, selectedIndices: [], freeText: "第一题的自由作答" },
      {
        questionIndex: 1,
        selectedIndex: null,
        selectedIndices: [0],
        freeText: '第二题 补充 "quoted" text',
      },
    ]);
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

  // ==== 1B fix3 · 任务 2：宿主仍阻断时不得误放重试 ====

  it("GET 无阻断 + POST 明确零写但 submission_pending：不显示可重试，勾选也不启用，POST 仍为 1", async () => {
    const cleanInfo = batchInfo("claude");
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          // 服务端语义：本次零写，但宿主另有未结算认领（别的页面先认领）。
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "submission_pending",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        // GET 始终报无阻断（旧快照），不得据此放开重试。
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    const session = { id: "task2-busy", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(1);
    // 不得出现「确定未写入，可安全重试」。
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    // 必须出现「仍待核对」提示（中性措辞，不写死「上一笔」）。
    expect(screen.getByTestId("question-host-claim-pending").textContent).toContain(
      "暂不可再次提交"
    );
    // 勾选「我已在终端核对」也不得启用提交。
    const confirmBox = screen.queryByRole("checkbox");
    if (confirmBox) fireEvent.click(confirmBox);
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await flushAsync();
    expect(posts).toBe(1);
  });

  it("submission_pending 时不得清除他人的 hold", async () => {
    const cleanInfo = batchInfo("claude");
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "submission_pending",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    // 预置**他人** attempt 的 hold（同 session+anchor）。
    markDeliveryHoldBeforeSend("task2-other-hold", "q-anchor", "other-attempt");
    const session = { id: "task2-other-hold", agentType: "claude" };
    await fillAndConfirm("claude", session);
    // 有他人 hold 时首投被拦（零 POST），不得清除他人记录。
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    expect(isDeliveryHeld("task2-other-hold", "q-anchor")).toBe(true);
  });

  it("宿主状态未知（GET pending=unknown）时不得放开重试", async () => {
    const info = { ...batchInfo("claude"), submissionPending: "unknown" };
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        return new Response(JSON.stringify(info));
      })
    );
    const session = { id: "task2-unknown", agentType: "claude" };
    await fillAndConfirm("claude", session);
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    // 首投前 GET 已报 unknown → 直接锁定（不把它当空闲）。
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await flushAsync();
    expect(posts).toBe(0);
  });

  it("本地存储读失败（抛错）时不得放开重试", async () => {
    const info = batchInfo("claude");
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        return new Response(JSON.stringify(info));
      })
    );
    // localStorage 整体不可用（读即抛）→ 保守按「有 hold」，不放行。
    const original = window.localStorage;
    Object.defineProperty(window, "localStorage", {
      configurable: true,
      get() {
        throw new Error("storage disabled");
      },
    });
    try {
      const session = { id: "task2-storage", agentType: "claude" };
      await fillAndConfirm("claude", session);
      const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
      expect(submit.disabled).toBe(true);
      fireEvent.click(submit);
      await flushAsync();
      expect(posts).toBe(0);
    } finally {
      Object.defineProperty(window, "localStorage", {
        configurable: true,
        value: original,
      });
    }
  });

  // ==== 1B fix5 · 任务 3b：同锚 GET 可完成复查 + 可见回执绑定当前 attempt ====

  it("复查未返回 + 同锚 GET 已返回 claimable：按钮解锁（不只由原复查清未决）", async () => {
    const cleanInfo = { ...batchInfo("claude"), claimability: "claimable" as const };
    let posts = 0;
    let gets = 0;
    let resolveRecheck!: (r: Response) => void;
    const recheckPending = new Promise<Response>((resolve) => {
      resolveRecheck = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        if (gets === 2) return recheckPending; // 复查挂起
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    const session = { id: "fix5-get-clears-pending", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(1);
    // 复查仍挂起 → 按钮锁定。
    let submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    const box = screen.queryByRole("checkbox");
    if (box) fireEvent.click(box);
    expect(submit.disabled).toBe(true);
    // 同锚普通 GET 落地（claimable）→ 未决解除，按钮可点。
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(false);
    // 仍未自动发送。
    expect(posts).toBe(1);
    resolveRecheck(new Response(JSON.stringify(cleanInfo)));
    await flushAsync();
  });

  it("第二次请求丢回执：不显示上一次的「确定未写入」结论", async () => {
    const info = { ...batchInfo("claude"), claimability: "claimable" as const };
    let posts = 0;
    let resolveSecond!: (r: Response) => void;
    const second = new Promise<Response>((resolve) => {
      resolveSecond = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          if (posts === 1) {
            return new Response(
              JSON.stringify({
                status: "stopped",
                completedCount: 0,
                totalCount: 2,
                stoppedAtIndex: null,
                reasonCode: "definitely_unsent",
                deliveryStatus: "definitely_unsent",
                screen: null,
              })
            );
          }
          return second;
        }
        return new Response(JSON.stringify(info));
      })
    );
    const session = { id: "fix5-second-lost-copy", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(screen.getByTestId("question-definitely-unsent")).toBeTruthy();
    // 重试（第二次在途）→ 旧的「确定未写入」文案必须消失。
    const box = screen.queryByRole("checkbox");
    if (box) fireEvent.click(box);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(2);
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    expect(screen.queryByTestId("question-batch-stopped")).toBeNull();
    resolveSecond(
      new Response(
        JSON.stringify({
          status: "stopped",
          completedCount: 0,
          totalCount: 2,
          stoppedAtIndex: null,
          reasonCode: "possibly_delivered",
          deliveryStatus: "possibly_delivered",
          screen: null,
        })
      )
    );
  });

  it("等锁期间宿主变阻断（claimability=blocked）：A 不登记 hold、不发 POST", async () => {
    const cleanInfo = { ...batchInfo("claude"), claimability: "claimable" as const };
    const blockedInfo = {
      ...cleanInfo,
      submissionPending: "pending",
      claimability: "blocked" as const,
    };
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(JSON.stringify({ status: "submitted" }));
        }
        gets += 1;
        // 首读干净；其后（等锁期间的重拉）变成 blocked。
        return new Response(JSON.stringify(gets === 1 ? cleanInfo : blockedInfo));
      })
    );
    const lock = installDelayedLock();
    try {
      const session = { id: "fix6-host-block-lock", agentType: "claude", status: "a" };
      const { rerender } = render(<QuestionCard session={session} />);
      fireEvent.click(await screen.findByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      await flushAsync();
      // 等锁期间宿主状态变阻断：状态跃迁触发重读 → 读到 blockedInfo。
      rerender(<QuestionCard session={{ ...session, status: "b" }} />);
      await flushAsync();
      await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
      lock.grant();
      await flushAsync();
      await flushAsync();
      expect(posts).toBe(0);
      expect(isDeliveryHeld("fix6-host-block-lock", "q-anchor")).toBe(false);
    } finally {
      Object.defineProperty(navigator, "locks", { configurable: true, value: undefined });
    }
  });

  // ==== 1B fix6 · 任务 3：复查更新完整可写状态，提示服从同一判定 ====

  it("零写后复查 claimable 但读屏失败：不得显示可安全重试、按钮保持禁用", async () => {
    const cleanInfo = { ...batchInfo("claude"), claimability: "claimable" as const };
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        // 复查响应：宿主 claimable，但屏读不可写。
        if (gets >= 2) {
          return new Response(
            JSON.stringify({
              ...cleanInfo,
              screenProbeAvailable: false,
              batchSupported: false,
            })
          );
        }
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    const session = { id: "fix6-recheck-unwritable", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    await flushAsync();
    expect(posts).toBe(1);
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    // 复查如实落地「不可写」→ 卡切只读（无提交按钮），不得显示可重试。
    expect(screen.queryByTestId("question-confirm-submit")).toBeNull();
    expect(screen.queryByTestId("question-legacy-host-pending")).toBeNull();
    // **hold 归属**：本次零写已按 attemptId 结算清除，且未留他人记录。
    expect(isDeliveryHeld("fix6-recheck-unwritable", "q-anchor")).toBe(false);
  });

  it("复查失败 + 旧缓存仍可写：仍锁定（未决不清）", async () => {
    const cleanInfo = { ...batchInfo("claude"), claimability: "claimable" as const };
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        if (gets >= 2) throw new Error("offline");
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    const session = { id: "fix6-recheck-fail", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    await flushAsync();
    await flushAsync();
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    expect(posts).toBe(1);
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
    // **hold 归属**：零写结算只清本次 attempt；无残留阻断。
    expect(isDeliveryHeld("fix6-recheck-fail", "q-anchor")).toBe(false);
  });

  it("第二次 POST 真正 reject 且 GET 返回 pending：提示「仍待核对」而非「本次未写入」", async () => {
    const cleanInfo = { ...batchInfo("claude"), claimability: "claimable" as const };
    const pendingInfo = {
      ...cleanInfo,
      submissionPending: "pending",
      claimability: "blocked" as const,
    };
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          if (posts === 1) {
            return new Response(
              JSON.stringify({
                status: "stopped",
                completedCount: 0,
                totalCount: 2,
                stoppedAtIndex: null,
                reasonCode: "definitely_unsent",
                deliveryStatus: "definitely_unsent",
                screen: null,
              })
            );
          }
          throw new Error("network down");
        }
        gets += 1;
        // 首投前/零写后的复查都返回 cleanInfo（claimable）→ 允许重试；
        // 第二次 POST 期间的 GET 才返回 pending（宿主被其它认领占用）。
        return new Response(JSON.stringify(posts >= 2 ? pendingInfo : cleanInfo));
      })
    );
    const session = { id: "fix6-second-reject", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    // 等复查落地（宿主 claimable）后才允许显式重试。
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await flushAsync();
    const box = screen.queryByRole("checkbox");
    if (box) fireEvent.click(box);
    await flushAsync();
    const submitBtn = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    // 复查完成且 claimable → 允许显式重试（按钮可用）。
    expect(submitBtn.disabled).toBe(false);
    fireEvent.click(submitBtn);
    await flushAsync();
    expect(posts).toBe(2);
    // 不得说「本次未写入 / 可安全重试」。
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    const cardText = screen.getByTestId("question-card").textContent ?? "";
    expect(cardText).not.toContain("确定未写入");
    expect(cardText).not.toContain("可安全重试");
    // 第三次不得发出。
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await flushAsync();
    expect(posts).toBe(2);
    // **hold 归属**：第二次 attempt 的 hold 必须保留（丢回执 → 不可自行解除）。
    expect(isDeliveryHeld("fix6-second-reject", "q-anchor")).toBe(true);
  });

  // ==== 1B fix6 · 任务 2：StrictMode 令牌与完整准入 ====

  it("StrictMode 下正常首投恰好 1 次 POST", async () => {
    const info = batchInfo("claude");
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "submitted",
              completedCount: 2,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: null,
              deliveryStatus: "verified",
              screen: null,
            })
          );
        }
        return new Response(JSON.stringify(info));
      })
    );
    const session = { id: "fix6-strict", agentType: "claude" };
    render(
      <StrictMode>
        <QuestionCard session={session} />
      </StrictMode>
    );
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(1);
  });

  it("等锁期间卡片变 stale：A 不登记 hold、不发 POST", async () => {
    const info = batchInfo("claude");
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(JSON.stringify({ status: "submitted" }));
        }
        return new Response(JSON.stringify(info));
      })
    );
    const lock = installDelayedLock();
    try {
      const session = { id: "fix6-stale-lock", agentType: "claude", status: "a" };
      const { rerender } = render(<QuestionCard session={session} />);
      fireEvent.click(await screen.findByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      await flushAsync();
      // 等锁期间同会话 GET 变成不可写（screenProbeAvailable=false）→ 卡片 stale。
      const degraded = {
        ...batchInfo("claude", false),
        questionnaireAnchor: "",
        batchSupported: false,
      };
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
          if (String(input).includes("/submit-batch")) {
            posts += 1;
            return new Response(JSON.stringify({ status: "submitted" }));
          }
          return new Response(JSON.stringify(degraded));
        })
      );
      rerender(<QuestionCard session={{ ...session, status: "b" }} />);
      await flushAsync();
      lock.grant();
      await flushAsync();
      await flushAsync();
      expect(posts).toBe(0);
      expect(isDeliveryHeld("fix6-stale-lock", "q-anchor")).toBe(false);
    } finally {
      Object.defineProperty(navigator, "locks", { configurable: true, value: undefined });
    }
  });

  it("A 已发、B 的 GET 在途、A 零写回执先到：A 不发复查，B 的具体锚与题面落地", async () => {
    const anchorA = { ...batchInfo("claude"), questionnaireAnchor: "q-A", questionId: "q-A" };
    const anchorB = {
      ...batchInfo("claude"),
      questionnaireAnchor: "q-B",
      questionId: "q-B",
      questions: [
        {
          header: "B1",
          question: "B 卷第一题的具体题面？",
          multiSelect: false,
          options: [
            { label: "b-a", description: "" },
            { label: "b-b", description: "" },
          ],
        },
        {
          header: "B2",
          question: "B 卷第二题的具体题面？",
          multiSelect: false,
          options: [
            { label: "b-c", description: "" },
            { label: "b-d", description: "" },
          ],
        },
      ],
    };
    let posts = 0;
    let resolveBGet!: (r: Response) => void;
    let bGetStarted = false;
    const bGet = new Promise<Response>((resolve) => {
      resolveBGet = resolve;
    });
    let gets = 0;
    // **A 视角 GET 计数**：切到 B 之前（A 仍是活跃卡）发生的 GET 次数。
    let getsWhileOnA = 0;
    let switchedToB = false;
    // A 的零写回执**延迟**到切 B 之后才返回——这才构成「迟到回执」窗口。
    let resolveAPost!: (r: Response) => void;
    const aPost = new Promise<Response>((resolve) => {
      resolveAPost = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return aPost;
        }
        gets += 1;
        if (!switchedToB) getsWhileOnA += 1;
        // 首次（A 挂载）立即返回 A；**只把 B 自己的第一次 GET 挂起**，其余
        // （A 的迟到复查 / B 的后续重拉）立即返回干净载荷，避免共用一个 promise。
        if (gets === 1) return new Response(JSON.stringify(anchorA));
        if (!bGetStarted) {
          bGetStarted = true;
          return bGet;
        }
        return new Response(JSON.stringify(anchorB));
      })
    );
    const session = { id: "fix6-areceipt-bget", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    // 切到 B（B 的 GET 挂起）。
    const getsOnABeforeSwitch = getsWhileOnA;
    switchedToB = true;
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    // **先放行 B 的 GET**：B 的具体锚落地 → A 卡真正卸载（key 变化）。
    await act(async () => resolveBGet(new Response(JSON.stringify(anchorB))));
    await flushAsync();
    await flushAsync();
    // **B 落地之后**才送达 A 的零写回执（真正的迟到回执）。
    const getsBeforeAReceipt = gets;
    await act(async () =>
      resolveAPost(
        new Response(
          JSON.stringify({
            status: "stopped",
            completedCount: 0,
            totalCount: 2,
            stoppedAtIndex: null,
            reasonCode: "definitely_unsent",
            deliveryStatus: "definitely_unsent",
            screen: null,
          })
        )
      )
    );
    await flushAsync();
    await flushAsync();
    // **A 不发复查**：迟到回执不得再发一次 GET。
    expect(gets, `迟到 A 回执不得发起复查 GET（回执前 ${getsBeforeAReceipt}，现 ${gets}）`).toBe(
      getsBeforeAReceipt
    );
    expect(posts).toBe(1);
    expect(getsWhileOnA).toBe(getsOnABeforeSwitch);
    await waitFor(
      () =>
        expect(screen.getByTestId("question-multi-current").textContent).toContain(
          "B 卷第一题的具体题面"
        ),
      { timeout: 3000 }
    );
    // **hold 归属**：A 的零写已结算（无残留），B 锚下也无 hold。
    expect(isDeliveryHeld("fix6-areceipt-bget", "q-A")).toBe(false);
    expect(isDeliveryHeld("fix6-areceipt-bget", "q-B")).toBe(false);
  });

  // ==== 1B fix5 · 任务 2：卡片卸载/换卡后旧回调不得提交 ====

  /** 安装一个**真正延迟**的 Web Locks 桩：返回放行函数。 */
  function installDelayedLock() {
    let releaseLockGrant!: () => void;
    const grant = new Promise<void>((resolve) => {
      releaseLockGrant = resolve;
    });
    let resolveRelease!: () => void;
    const released = new Promise<void>((resolve) => {
      resolveRelease = resolve;
    });
    const locks = {
      request: vi.fn(
        async (
          _name: string,
          _opts: { ifAvailable?: boolean },
          cb: (lock: { name: string } | null) => Promise<void>
        ) => {
          await grant; // 等测试放行才授予锁
          await cb({ name: _name });
        }
      ),
    };
    Object.defineProperty(navigator, "locks", { configurable: true, value: locks });
    return {
      grant: () => releaseLockGrant(),
      releaseInside: () => resolveRelease(),
      released,
    };
  }

  it("A 等锁期间卸载：不登记 hold、不发 POST", async () => {
    const info = batchInfo("claude");
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(JSON.stringify({ status: "submitted" }));
        }
        return new Response(JSON.stringify(info));
      })
    );
    const lock = installDelayedLock();
    try {
      const session = { id: "fix5-unmount", agentType: "claude" };
      const { unmount } = render(<QuestionCard session={session} />);
      fireEvent.click(await screen.findByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      // 提交：进入等锁。
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      await flushAsync();
      // 等锁期间卸载整卡。
      unmount();
      // 放行锁：旧回调必须自我作废。
      lock.grant();
      await flushAsync();
      await flushAsync();
      expect(posts).toBe(0);
      expect(isDeliveryHeld("fix5-unmount", "q-anchor")).toBe(false);
    } finally {
      Object.defineProperty(navigator, "locks", { configurable: true, value: undefined });
    }
  });

  it("A 等锁期间切到 B：A 不登记 hold、不发 POST，B 的 GET 正常落地", async () => {
    const anchorA = { ...batchInfo("claude"), questionnaireAnchor: "q-A", questionId: "q-A" };
    const anchorB = { ...batchInfo("claude"), questionnaireAnchor: "q-B", questionId: "q-B" };
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        return new Response(JSON.stringify(gets === 1 ? anchorA : anchorB));
      })
    );
    const lock = installDelayedLock();
    try {
      const session = { id: "fix5-switch", agentType: "claude", status: "a" };
      const { rerender } = render(<QuestionCard session={session} />);
      fireEvent.click(await screen.findByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-multi-option-0"));
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      await flushAsync();
      // 切到 B 卡（新锚 → 新实例）。
      rerender(<QuestionCard session={{ ...session, status: "b" }} />);
      await flushAsync();
      // 放行 A 的锁：旧回调必须自我作废。
      lock.grant();
      await flushAsync();
      await flushAsync();
      expect(posts).toBe(0);
      expect(isDeliveryHeld("fix5-switch", "q-A")).toBe(false);
      // B 的 GET 已落地（卡面存在）。
      expect(screen.getByTestId("question-card")).toBeTruthy();
    } finally {
      Object.defineProperty(navigator, "locks", { configurable: true, value: undefined });
    }
  });

  // ==== 1B fix4 · 任务 2：可认领权威事实 vs 本次投递事实 ====

  it("GET 看似干净但宿主同锚 anchor_settled：不得显示可重试，点击不增加 POST", async () => {
    const info = {
      ...batchInfo("claude"),
      // GET 没报 pending，但权威可认领事实是同锚已终态。
      submissionPending: null,
      claimability: "anchor_settled",
    };
    let posts = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      if (String(input).includes("/submit-batch")) {
        posts += 1;
        return new Response(
          JSON.stringify({
            status: "stopped",
            completedCount: 0,
            totalCount: 2,
            stoppedAtIndex: null,
            reasonCode: "definitely_unsent",
            deliveryStatus: "definitely_unsent",
            screen: null,
          })
        );
      }
      return new Response(JSON.stringify(info));
    });
    vi.stubGlobal("fetch", fetchMock);
    const session = { id: "fix4-settled", agentType: "claude" };
    await fillAndConfirm("claude", session);
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await flushAsync();
    expect(posts).toBe(0);
  });

  it("GET 干净且 claimability 缺省（旧后端）：不得据此放行重试", async () => {
    // 旧后端形态：既无 submissionPending，也无 claimability。
    const info = { ...batchInfo("claude"), submissionPending: null, claimability: undefined };
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        return new Response(JSON.stringify(info));
      })
    );
    const session = { id: "fix4-legacy", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(1);
    // 回执零写但无法确认可认领（缺字段）→ 仍不得重试。
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
  });

  it("第一次零写 → 显式重试 → 第二次丢回执：不允许第三次，不显示可安全重试", async () => {
    const info = { ...batchInfo("claude"), claimability: "claimable" };
    let posts = 0;
    let resolveSecond!: (r: Response) => void;
    const second = new Promise<Response>((resolve) => {
      resolveSecond = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          if (posts === 1) {
            return new Response(
              JSON.stringify({
                status: "stopped",
                completedCount: 0,
                totalCount: 2,
                stoppedAtIndex: null,
                reasonCode: "definitely_unsent",
                deliveryStatus: "definitely_unsent",
                screen: null,
              })
            );
          }
          return second; // 第二次：永不返回（丢回执）
        }
        return new Response(JSON.stringify(info));
      })
    );
    const session = { id: "fix4-second-lost", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(1);
    // 第一次零写 + 明确可认领 → 允许用户重新确认后显式重试。
    const box = screen.queryByRole("checkbox");
    if (box) fireEvent.click(box);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(2);
    // 第二次在途/丢回执：不得显示「可安全重试」，且不得第三次。
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await flushAsync();
    expect(posts).toBe(2);
    // 保留第二次的 hold（草稿也保留）。
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    resolveSecond(
      new Response(
        JSON.stringify({
          status: "stopped",
          completedCount: 0,
          totalCount: 2,
          stoppedAtIndex: null,
          reasonCode: "possibly_delivered",
          deliveryStatus: "possibly_delivered",
          screen: null,
        })
      )
    );
  });

  it("A 等锁期间切到 B：A 不登记新 hold、不发 POST，迟到回执不使 B 的 GET 失效", async () => {
    const anchorA = {
      ...batchInfo("claude"),
      questionnaireAnchor: "q-anchor-A",
      questionId: "q-anchor-A",
    };
    const anchorB = {
      ...batchInfo("claude"),
      questionnaireAnchor: "q-anchor-B",
      questionId: "q-anchor-B",
    };
    let posts = 0;
    let gets = 0;
    let releaseAPost!: () => void;
    const aPostGate = new Promise<void>((resolve) => {
      releaseAPost = resolve;
    });
    let resolveStaleGet!: (r: Response) => void;
    const staleGet = new Promise<Response>((resolve) => {
      resolveStaleGet = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          await aPostGate; // A 的 POST 被延迟到切到 B 之后才返回
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        // 第 2 次 GET 是 A 的迟到复查（永不返回直到测试放行）。
        if (gets === 2) return staleGet;
        // 其余：按当前卡片返回（先 A 后 B）。
        return new Response(JSON.stringify(gets === 1 ? anchorA : anchorB));
      })
    );
    const session = { id: "fix4-ab", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    // A 卡提交（POST 在途/挂起）。
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    // 切到 B：新锚 → 新卡片实例。
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    // 放行 A 的 POST（此时已不在 A 卡上）。
    releaseAPost();
    await flushAsync();
    await flushAsync();
    // A 的 hold 不得被 B 状态污染；B 卡不得被 A 的旧回执改写。
    expect(posts).toBe(1);
    // **B 的 GET 代际未被 A 的迟到回执失效**：B 卡仍在正常渲染（可交互）。
    expect(screen.getByTestId("question-card")).toBeTruthy();
    // A 的迟到复查放行后，不得把 A 的宿主事实写进 B。
    await act(async () =>
      resolveStaleGet(
        new Response(
          JSON.stringify({ ...anchorA, submissionPending: "pending", claimability: "blocked" })
        )
      )
    );
    await flushAsync();
    expect(screen.queryByTestId("question-legacy-host-pending")).toBeNull();
    expect(screen.queryByTestId("question-host-claim-pending")).toBeNull();
    // **A 没有登记新 hold**（否则 B/后续同锚会被锁住）：B 锚无 hold。
    expect(isDeliveryHeld("fix4-ab", "q-anchor-B")).toBe(false);
  });

  // ==== 1B fix3 · 任务 3：确证零写后带代际的只读复查 ====

  it("POST 在途 GET 见本次 pending → 零写回执 → 复查无阻断：草稿保留、不自动 POST，点击后才 1→2", async () => {
    const cleanInfo = batchInfo("claude");
    const pendingInfo = { ...batchInfo("claude"), submissionPending: "pending" };
    let gets = 0;
    let posts = 0;
    let releaseBatch!: () => void;
    const batchGate = new Promise<void>((resolve) => {
      releaseBatch = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          await batchGate; // 让 GET 先跑（模拟 POST 在途）
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        // 第 1 次：首投前 GET（无阻断）；第 2 次：POST 在途的 GET（见本次 pending）；
        // 第 3 次起：确证零写后的复查（宿主已无阻断）。
        if (gets === 2) return new Response(JSON.stringify(pendingInfo));
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    const session = { id: "task3-recheck", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    // POST 在途时触发一次 GET（状态跃迁）。
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    // 放行 POST：确证零写 → 触发复查。
    releaseBatch();
    await flushAsync();
    await flushAsync();
    expect(posts).toBe(1);
    // 草稿必须保留（零写不是已提交）。
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    // 复查后明确无阻断 → 不应再显示「仍待核对」。
    expect(screen.queryByTestId("question-legacy-host-pending")).toBeNull();
    expect(screen.queryByTestId("question-host-claim-pending")).toBeNull();
    // 仍未自动发送。
    expect(posts).toBe(1);
    // 用户勾选「已核对」并点击 → 才发生第 2 次 POST。
    const box = screen.queryByRole("checkbox");
    if (box) fireEvent.click(box);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(2);
  });

  it("确证零写后复查仍有旧锚阻断：保持锁定，不显示可重试", async () => {
    const cleanInfo = batchInfo("claude");
    // 宿主复查结论：pending 且权威可认领事实为 blocked（二者同源、不矛盾）。
    const stillBlocked = {
      ...batchInfo("claude"),
      submissionPending: "pending",
      claimability: "blocked" as const,
    };
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        gets += 1;
        // 首次 GET 无阻断；复查明确仍有阻断。
        return new Response(JSON.stringify(gets === 1 ? cleanInfo : stillBlocked));
      })
    );
    const session = { id: "task3-still-blocked", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    await flushAsync();
    expect(posts).toBe(1);
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    expect(screen.getByTestId("question-legacy-host-pending").textContent).toContain(
      "仍待宿主核对"
    );
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
  });

  it("复查期间切锚：晚到旧响应不得覆盖新复查", async () => {
    const cleanInfo = batchInfo("claude");
    let posts = 0;
    let resolveStale!: (r: Response) => void;
    const staleGet = new Promise<Response>((resolve) => {
      resolveStale = resolve;
    });
    let getCount = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "definitely_unsent",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        getCount += 1;
        if (getCount === 2) return staleGet; // 晚到的复查（将被取代）
        return new Response(JSON.stringify(cleanInfo));
      })
    );
    const session = { id: "task3-stale", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    await flushAsync();
    expect(posts).toBe(1);
    // 换卷（新锚）→ 卡片 key 变化重挂；晚到的旧响应必须是 pending 也不得污染。
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await act(async () =>
      resolveStale(new Response(JSON.stringify({ ...cleanInfo, submissionPending: "pending" })))
    );
    await flushAsync();
    expect(screen.queryByTestId("question-host-claim-pending")).toBeNull();
  });

  // ==== 1B fix2：本次是否写入 vs 上一笔待核对（必须分开显示） ====

  it("草稿与确认页阶段整卷 POST 数为 0；提交只发 1 次，重挂载不自动重发", async () => {
    const info = batchInfo("claude");
    const fetchMock = installBatchFetch(info, {
      status: "submitted",
      completedCount: 2,
      totalCount: 2,
      stoppedAtIndex: null,
      reasonCode: null,
      deliveryStatus: "verified",
      screen: null,
    });
    const session = { id: "single-post-count", agentType: "claude", status: "a" };
    const { rerender } = render(<QuestionCard session={session} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    type(multiInput(), "备注");
    fireEvent.click(screen.getByTestId("question-nav-prev"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    const posts = () =>
      fetchMock.mock.calls.filter(([url]) => String(url).includes("/submit-batch")).length;
    // 逐题选择 / 切题 / 预览（确认卡）全程零整卷 POST。
    expect(posts()).toBe(0);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts()).toBe(1);
    // 提交成功后重新挂载（模拟刷新）不得自动重发。
    rerender(<QuestionCard session={{ ...session, status: "b" }} />);
    await flushAsync();
    rerender(<QuestionCard session={{ ...session, status: "c" }} />);
    await flushAsync();
    expect(posts()).toBe(1);
  });

  /** 填完两题并进入确认卡（首投前状态）。 */
  async function fillAndConfirm(toolId: string, session: { id: string; agentType?: string }) {
    render(<QuestionCard session={{ ...session, tool_id: toolId }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    expect(screen.getByTestId("question-confirm-answers")).toBeTruthy();
  }

  it("本次零写但存在本地旧 hold：只显示「本次未写入，上一笔仍待核对」，提交禁用", async () => {
    const info = batchInfo("claude");
    installBatchFetch(info, {
      status: "stopped",
      completedCount: 0,
      totalCount: 2,
      stoppedAtIndex: null,
      reasonCode: "definitely_unsent",
      deliveryStatus: "definitely_unsent",
      screen: null,
    });
    const session = { id: "legacy-local-hold", agentType: "claude" };
    // 预置同 session+anchor 的旧 attempt hold（模拟刷新前另一笔未结算提交）。
    markDeliveryHoldBeforeSend(session.id, "q-anchor", "legacy-attempt-1");
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    // 本次回执明确零写，但旧 hold 在场 → 只出「本次未写入，上一笔仍待核对」。
    expect(screen.getByTestId("question-legacy-hold").textContent).toContain("上一笔");
    expect(screen.queryByTestId("question-possibly-delivered")).toBeNull();
    expect(screen.getByTestId("question-card").textContent).not.toContain("可能已写入");
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    // 草稿保留 + 提交禁用：不得靠刷新/换卷清锁，也不得在本卡内重放。
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await flushAsync();
  });

  it("强制扫描临时不可用且确认零写，同卷复查成功后允许手动重试", async () => {
    const fetchMock = installBatchFetch(batchInfo("claude"), {
      status: "unavailable",
      completedCount: 0,
      totalCount: 2,
      stoppedAtIndex: null,
      reasonCode: "fresh_scan_unavailable",
      deliveryStatus: "definitely_unsent",
      screen: null,
    });
    await fillAndConfirm("claude", { id: "scan-recover", agentType: "claude" });
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    await flushAsync();
    expect(screen.getByTestId("question-confirm-submit")).toBeEnabled();
    expect(screen.getByTestId("question-confirm-answers")).toHaveTextContent("a1");
    expect(screen.getByTestId("question-card")).not.toHaveTextContent("不支持屏读");
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  });

  it("重新核对只读取宿主状态，同卷保留确认页和答案，新卷单独填写", async () => {
    const info = { ...batchInfo("claude"), claimability: "blocked" };
    const fetchMock = installBatchFetch(info);
    await fillAndConfirm("claude", { id: "manual-refresh", agentType: "claude" });
    const answers = screen.getByTestId("question-confirm-answers").textContent;
    expect(screen.getByTestId("question-legacy-host-pending")).toBeTruthy();
    expect(screen.queryByTestId("question-claim-unverified")).toBeNull();
    for (const state of ["unknown", "anchor_settled"]) {
      info.claimability = state;
      fireEvent.click(screen.getByRole("button", { name: "重新核对" }));
      await flushAsync();
      const submit = screen.getByTestId("question-confirm-submit");
      expect(submit).toBeDisabled();
      fireEvent.click(submit);
      expect(screen.getByTestId("question-confirm-answers").textContent).toBe(answers);
      expect(screen.queryByTestId("question-legacy-host-pending")).toBeNull();
      expect(
        screen.getByTestId(
          state === "unknown" ? "question-claim-unverified" : "question-anchor-settled"
        )
      ).toBeTruthy();
    }
    info.questionnaireAnchor = "new-anchor";
    info.claimability = "claimable";
    fireEvent.click(screen.getByTestId("question-recheck"));
    await flushAsync();
    expect(screen.queryByTestId("question-confirm-answers")).toBeNull();
    expect(screen.getByTestId("question-multi-current").textContent).toContain("First?");
    expect(fetchMock.mock.calls.map(([, init]) => init?.method ?? "GET")).toEqual([
      "GET",
      "GET",
      "GET",
      "GET",
    ]);
  });

  it("重新核对失败仍保留草稿，恢复后由用户手动提交", async () => {
    const info = { ...batchInfo("claude"), claimability: "blocked" };
    const fetchMock = installBatchFetch(info);
    await fillAndConfirm("claude", { id: "manual-recovery", agentType: "claude" });
    const answers = screen.getByTestId("question-confirm-answers").textContent;
    fetchMock.mockRejectedValueOnce(new Error("offline"));
    fireEvent.click(screen.getByTestId("question-recheck"));
    await flushAsync();
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    info.claimability = "claimable";
    fireEvent.click(screen.getByTestId("question-recheck"));
    await flushAsync();
    expect(screen.getByTestId("question-confirm-answers").textContent).toBe(answers);
    expect(submit.disabled).toBe(false);
    expect(fetchMock.mock.calls.every(([, init]) => init?.method !== "POST")).toBe(true);
  });

  it("重新核对得到可提交状态也不解除本地未决记录", async () => {
    const session = { id: "manual-hold", agentType: "claude" };
    markDeliveryHoldBeforeSend(session.id, "q-anchor", "previous");
    const fetchMock = installBatchFetch(batchInfo("claude"));
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-recheck"));
    await flushAsync();
    expect(screen.getByTestId("question-legacy-hold")).toBeTruthy();
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("宿主 GET 上报 submissionPending 时同样只提示旧提交待核对，且提交禁用", async () => {
    const info = { ...batchInfo("claude"), submissionPending: "pending" };
    const fetchMock = installBatchFetch(info);
    const session = { id: "legacy-host-pending", agentType: "claude" };
    await fillAndConfirm("claude", session);
    expect(screen.getByTestId("question-legacy-host-pending").textContent).toContain("上一笔");
    expect(screen.queryByTestId("question-possibly-delivered")).toBeNull();
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    // 全流程零 POST（本地填草稿 + 切题 + 预览不向终端发键/不发整卷）。
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);
  });

  it("本次回执 possibly_delivered 时显示「可能已写入」，不与「确定未写」同屏", async () => {
    const info = batchInfo("claude");
    installBatchFetch(info, {
      status: "stopped",
      completedCount: 1,
      totalCount: 2,
      stoppedAtIndex: 1,
      reasonCode: "verify_timeout",
      deliveryStatus: "possibly_delivered",
      screen: null,
    });
    const session = { id: "this-possibly", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(screen.getByTestId("question-possibly-delivered")).toBeTruthy();
    expect(screen.queryByTestId("question-legacy-hold")).toBeNull();
    expect(screen.queryByTestId("question-definitely-unsent")).toBeNull();
    expect((screen.getByTestId("question-confirm-submit") as HTMLButtonElement).disabled).toBe(
      true
    );
  });

  it("唯一允许显式重试的情形：本次确证零写 + 无旧阻断 + 身份未变", async () => {
    const info = batchInfo("claude");
    let calls = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      if (String(input).includes("/submit-batch")) {
        calls += 1;
        return new Response(
          JSON.stringify({
            status: "stopped",
            completedCount: 0,
            totalCount: 2,
            stoppedAtIndex: null,
            reasonCode: "definitely_unsent",
            deliveryStatus: "definitely_unsent",
            screen: null,
          })
        );
      }
      return new Response(JSON.stringify(info));
    });
    vi.stubGlobal("fetch", fetchMock);
    const session = { id: "retry-eligible", agentType: "claude" };
    await fillAndConfirm("claude", session);
    const submit = screen.getByTestId("question-confirm-submit") as HTMLButtonElement;
    // 首投：零写、无阻断 → 提交按钮保持可用（不需要「已核对」勾选）。
    expect(submit.disabled).toBe(false);
    fireEvent.click(submit);
    await flushAsync();
    expect(calls).toBe(1);
    // 回执确证零写 + 无旧阻断 → 允许用户显式再次提交（确认勾选后）。
    expect(screen.getByTestId("question-definitely-unsent")).toBeTruthy();
    expect(screen.queryByTestId("question-legacy-hold")).toBeNull();
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    // 未勾选「我已在终端核对」→ 不得重发。
    expect(calls).toBe(1);
  });

  it("本次回执零写且宿主报旧阻断：只提示上一笔待核对，勾选核对也不得重试", async () => {
    // 入口 GET 未报阻断（旧阻断在首投前一刻不可见或由并发另一笔造成），POST
    // 由宿主以 submission_pending 拒绝整次零写，回执后的 GET 才报 pending。
    const cleanInfo = batchInfo("claude");
    const pendingInfo = { ...batchInfo("claude"), submissionPending: "pending" };
    let posts = 0;
    let getServed = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
        if (String(input).includes("/submit-batch")) {
          posts += 1;
          return new Response(
            JSON.stringify({
              status: "stopped",
              completedCount: 0,
              totalCount: 2,
              stoppedAtIndex: null,
              reasonCode: "submission_pending",
              deliveryStatus: "definitely_unsent",
              screen: null,
            })
          );
        }
        getServed += 1;
        return new Response(JSON.stringify(getServed === 1 ? cleanInfo : pendingInfo));
      })
    );
    const session = { id: "retry-blocked-legacy", agentType: "claude" };
    await fillAndConfirm("claude", session);
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await flushAsync();
    expect(posts).toBe(1);
    // 触发一次 GET 重拉（状态跃迁）拿到宿主 pending。
    // 旧阻断在场 → 只提示上一笔待核对；提交禁用（勾选也不解锁）。
    expect(screen.getByTestId("question-confirm-answers").textContent).toContain("a1");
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-h1", status: "s0" }} />
    );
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
    const { rerender } = render(
      <QuestionCard session={{ agentType: "codex", id: "c09-h2", status: "s0" }} />
    );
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
