import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
// T08：会话选项（四类可用性、宽屏短标签、窄屏摘要、手机底部 Sheet）。
//
// 本文件先红后绿：SessionOptions 的实现必须满足这里的用户可见契约。
// 关键纪律（spec §9 / task-8 brief）：
// - 字段只来自已有能力提供者（/session-mode、ZCode session.selection），不发明字段；
// - 四类可用性：editable / readOnly / unavailable / unsupported；
//   只读无选择器，未支持项不占工具带；
// - Codex 模式与权限是两个独立字段；单轴工具不得补出第二轴；
// - ZCode provider → model 目录联动，model → thought 有效性重检；
// - 放宽权限必须二次确认，确认文案点名会话与放宽内容；
// - 写入未知/失败保留最后已知真实值，并提供重新核对；
// - 旧会话迟到的回执不得贴到新会话；
// - 开关面板不碰输入草稿、队列、发送/入队/终止。
import { createElement, useRef, useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import SessionOptionsSlot, {
  TerminalSessionOptions,
  ZCODE_OPTION_KEYS,
  classifyTerminalModeWriteError,
  projectTerminalModeOptions,
  projectZcodeOptions,
  reduceZcodeDraft,
  zcodeChoicesFor,
  type SessionOption,
  type SessionOptionChange,
  type SessionOptionWriteOutcome,
} from "@/mobile/SessionOptions";
import {
  ApiError,
  rememberConfirmedHostId,
  rememberSessionTool,
  resetConfirmedHostIdForTests,
  type SessionModeView,
} from "@/mobile/api";
import ModeBar from "@/mobile/ModeBar";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import {
  TERMINAL_MODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  beginSessionOptionRead,
  finishSessionOptionOperation,
  resetSessionOptionOperationsForTests,
  sessionOptionNeedsRecheck,
  sessionOptionTargetKey,
  setSessionOptionNeedsRecheck,
  shouldAcceptSessionOptionRead,
} from "@/mobile/session-option-operations";
import type { SelectionView } from "@/lib/api/zcodeControl";
import i18n from "@/i18n";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(() => {
  installConfirmedTarget({ hostId: "test-host" });
  resetSessionOptionOperationsForTests();
});

afterEach(() => {
  resetConfirmedTarget();
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const SID = "session_0000000000000000000000000000000a";
const SID_2 = "session_0000000000000000000000000000000b";

/** 一条可用字段（默认可编辑） */
function option(overrides: Partial<SessionOption> & Pick<SessionOption, "key">): SessionOption {
  return {
    label: overrides.key,
    current: null,
    availability: "editable",
    choices: [],
    ...overrides,
  };
}

/** Codex 二维视图（模式 + 权限两独立组）。
 *  修复轮 2 起工具带只接受「目标档直达」载荷：本夹具的模式组用 `tiers`
 *  （step=false、非 toggle），以便继续覆盖 Sheet/摘要主路径；真实 codex 的
 *  mode=toggle 不替代旧 ModeBar 由 SessionDetail 集成测试锁定。 */
function codexView(
  opts: {
    modeCurrent?: "plan" | "default";
    permissionCurrent?: "readOnly" | "default" | "acceptEdits" | "bypass" | null;
    questionPending?: boolean;
  } = {}
): SessionModeView {
  const modeCurrent = opts.modeCurrent ?? "plan";
  const permissionCurrent =
    opts.permissionCurrent === undefined ? "default" : opts.permissionCurrent;
  return {
    tool: "codex",
    current: modeCurrent,
    currentLabel: modeCurrent === "plan" ? "计划" : "操作",
    readback: true,
    switchKind: "slashCommand",
    structure: "twoAxis",
    questionPending: opts.questionPending,
    groups: [
      {
        id: "mode",
        label: "模式",
        step: false,
        readback: true,
        layout: "tiers",
        current: modeCurrent,
        currentLabel: modeCurrent === "plan" ? "计划" : "操作",
        currentSource: "screen",
        tiers: [
          { mode: "default", label: "操作", selectable: true },
          { mode: "plan", label: "计划", selectable: true },
        ],
        legacy: [],
      },
      {
        id: "permission",
        label: "权限",
        step: false,
        readback: true,
        layout: "picker",
        current: permissionCurrent,
        currentLabel:
          permissionCurrent === null
            ? null
            : permissionCurrent === "readOnly"
              ? "只读"
              : permissionCurrent === "default"
                ? "默认"
                : permissionCurrent === "acceptEdits"
                  ? "自动审批"
                  : "完全信任",
        currentSource: permissionCurrent === null ? "null" : "screen",
        tiers: [
          { mode: "readOnly", label: "只读", selectable: true },
          { mode: "default", label: "默认", selectable: true },
          { mode: "acceptEdits", label: "自动审批", selectable: true },
          { mode: "bypass", label: "完全信任", selectable: true },
        ],
        legacy: [],
      },
    ],
  };
}

/** Kimi 二维视图：权限组使用 kimi 自己的标签（总是询问/按需询问/永不询问）。 */
function kimiTwoAxis(): SessionModeView {
  return {
    tool: "kimi",
    current: "default",
    currentLabel: "默认",
    readback: true,
    switchKind: "slashCommand",
    structure: "twoAxis",
    groups: [
      {
        id: "mode",
        label: "模式",
        step: false,
        readback: true,
        layout: "tiers",
        current: "default",
        currentLabel: "默认",
        tiers: [
          { mode: "default", label: "默认", selectable: true },
          { mode: "plan", label: "计划", selectable: true },
        ],
        legacy: [],
      },
      {
        id: "permission",
        label: "权限",
        step: false,
        readback: true,
        layout: "tiers",
        current: "default",
        currentLabel: "总是询问",
        tiers: [
          { mode: "default", label: "总是询问", selectable: true },
          { mode: "acceptEdits", label: "按需询问", selectable: true },
          { mode: "bypass", label: "永不询问", selectable: true },
        ],
        legacy: [],
      },
    ],
  };
}

/** OpenCode 单轴视图（只有模式轴——不得补出权限） */
function opencodeSingleAxis(): SessionModeView {
  return {
    tool: "opencode",
    current: "default",
    currentLabel: "默认",
    readback: true,
    switchKind: "shiftTab",
    structure: "singleAxis",
    groups: [
      {
        id: "mode",
        label: "模式",
        step: true,
        readback: true,
        layout: "tiers",
        current: "default",
        currentLabel: "默认",
        tiers: [
          { mode: "default", label: "默认", selectable: true },
          { mode: "plan", label: "计划", selectable: true },
        ],
        legacy: [],
      },
    ],
  };
}

function withUnknownMode(view: SessionModeView): SessionModeView {
  view.current = null;
  view.currentLabel = null;
  const mode = view.groups?.find((group) => group.id === "mode");
  if (mode !== undefined) {
    mode.current = null;
    mode.currentLabel = null;
    mode.currentSource = "null";
  }
  return view;
}

/** ZCode selection 目录夹具：provider A 有 m1(high/low)/m2(low)；provider B 有 m3(medium)/m4(high/low) */
function zcodeSelection(): SelectionView {
  return {
    provider: "a",
    model: "m1",
    thought: "high",
    models: [
      { modelId: "m1", thoughtLevels: ["high", "low"] },
      { modelId: "m2", thoughtLevels: ["low"] },
    ],
    providers: [
      {
        providerId: "a",
        label: "Provider A",
        models: [
          { modelId: "m1", thoughtLevels: ["high", "low"] },
          { modelId: "m2", thoughtLevels: ["low"] },
        ],
        available: true,
        availabilityKnown: true,
      },
      {
        providerId: "b",
        label: "Provider B",
        models: [
          { modelId: "m3", thoughtLevels: ["medium"] },
          { modelId: "m4", thoughtLevels: ["high", "low"] },
        ],
        available: true,
        availabilityKnown: true,
      },
    ],
    mode: { effectiveMode: "build" },
  };
}

/** 四态 fixture：editable / readOnly / unavailable / unsupported。 */
function fourStateOptions(): SessionOption[] {
  return [
    option({
      key: "mode",
      label: "模式",
      current: "计划",
      availability: "editable",
      choices: [
        { value: "default", label: "操作" },
        { value: "plan", label: "计划" },
      ],
    }),
    option({
      key: "legacy",
      label: "旧字段",
      current: "默认",
      availability: "readOnly",
      choices: [],
    }),
    option({
      key: "permission",
      label: "权限",
      current: "默认",
      availability: "unavailable",
      choices: [{ value: "bypass", label: "完全信任" }],
      reason: "终端有待答的问题",
    }),
    option({
      key: "unsupported",
      label: "未支持字段",
      current: null,
      availability: "unsupported",
      choices: [],
      reason: "该工具未提供此字段",
    }),
  ];
}

/** 受控 deferred：模拟写入在途。 */
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

async function flush() {
  for (let i = 0; i < 6; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

describe("SessionOptions：字段投影与可用性", () => {
  it("只读模式字段保留当前值并禁止写入", () => {
    const result = projectTerminalModeOptions({
      ...codexView(),
      writeSupported: false,
    } as SessionModeView);
    expect(result.length).toBeGreaterThan(0);
    expect(result.every((item) => item.availability === "readOnly")).toBe(true);
    expect(result[0].current).toBe("计划");
  });
  it("Codex 模式与权限是两条独立字段，各自带当前值与选择集", () => {
    const options = projectTerminalModeOptions(codexView());
    expect(options.map((item) => item.key)).toEqual(["mode", "permission"]);
    const mode = options.find((item) => item.key === "mode")!;
    const permission = options.find((item) => item.key === "permission")!;
    expect(mode.availability).toBe("editable");
    expect(permission.availability).toBe("editable");
    expect(mode.current).toBe("计划");
    expect(permission.current).toBe("默认");
    expect(mode.choices.map((choice) => choice.value)).toEqual(["default", "plan"]);
    expect(permission.choices.map((choice) => choice.value)).toEqual([
      "readOnly",
      "default",
      "acceptEdits",
      "bypass",
    ]);
  });

  it("Codex 权限当前值未知 → unavailable（保留可读信息并说明原因），不伪造选择器", () => {
    const options = projectTerminalModeOptions(codexView({ permissionCurrent: null }), {});
    const permission = options.find((item) => item.key === "permission")!;
    expect(permission.current).toBeNull();
    expect(permission.availability).toBe("unavailable");
    expect(permission.reason).toBeTruthy();
  });

  it("问答待决是已证实的阻断 → 两组都 unavailable 且带原因", () => {
    const options = projectTerminalModeOptions(codexView({ questionPending: true }));
    expect(options).toHaveLength(2);
    expect(options.every((item) => item.availability === "unavailable")).toBe(true);
    expect(options.every((item) => typeof item.reason === "string" && item.reason.length > 0)).toBe(
      true
    );
  });

  it("单轴工具只产出一条模式字段，不补第二轴", () => {
    const options = projectTerminalModeOptions(opencodeSingleAxis());
    expect(options.map((item) => item.key)).toEqual(["mode"]);
    expect(options[0].availability).toBe("editable");
  });

  it("C1：OpenCode 当前未知仍保留已证安全的一步相对动作，且不发明权限轴", () => {
    const options = projectTerminalModeOptions(withUnknownMode(opencodeSingleAxis()));
    expect(options.map((item) => item.key)).toEqual(["mode"]);
    expect(options[0].current).toBeNull();
    expect(options[0].availability).toBe("editable");
    expect(options[0].control).toBe("step");
  });

  it("C1：Claude 当前未知不得盲步进包含完全信任的循环", () => {
    const view = withUnknownMode(opencodeSingleAxis());
    view.tool = "claude";
    view.groups![0].tiers = [
      { mode: "acceptEdits", label: "接受编辑", selectable: true },
      { mode: "plan", label: "计划", selectable: true },
      { mode: "bypass", label: "完全信任", selectable: true },
      { mode: "default", label: "默认", selectable: true },
    ];
    const options = projectTerminalModeOptions(view);
    expect(options).toHaveLength(1);
    expect(options[0].current).toBeNull();
    expect(options[0].availability).toBe("unavailable");
    expect(options[0].choices).toEqual([]);
  });

  it("C1：Kimi 当前未知仍可从确定目标直达 /plan on，权限未知不随之放开", () => {
    const view = withUnknownMode(kimiTwoAxis());
    const options = projectTerminalModeOptions(view);
    const mode = options.find((item) => item.key === "mode")!;
    expect(mode.current).toBeNull();
    expect(mode.availability).toBe("editable");
    expect(mode.choices.map((choice) => choice.value)).toEqual(["default", "plan"]);

    view.groups![1].current = null;
    view.groups![1].currentLabel = null;
    view.groups![1].currentSource = "null";
    const permission = projectTerminalModeOptions(view).find((item) => item.key === "permission")!;
    expect(permission.availability).toBe("unavailable");
  });

  it("Kimi 底栏仅展示本会话模型与思考强度，不能切换", () => {
    const kimiSettings = { model: "Muse Ember 1.1 Free", thinking: "high" };
    for (const writeSupported of [true, false]) {
      const options = projectTerminalModeOptions({
        ...kimiTwoAxis(),
        kimiSettings,
        writeSupported,
      });
      expect(options.slice(2)).toMatchObject([
        { key: "kimi.model", current: kimiSettings.model, availability: "readOnly", choices: [] },
        { key: "kimi.thinking", current: "high", availability: "readOnly", choices: [] },
      ]);
    }
    expect(projectTerminalModeOptions({ ...codexView(), kimiSettings })).toHaveLength(2);
  });

  it("Kimi 权限字段使用工具自己的标签，不被通用档名覆盖", () => {
    const options = projectTerminalModeOptions(kimiTwoAxis());
    expect(options.map((item) => item.key)).toEqual(["mode", "permission"]);
    const permission = options.find((item) => item.key === "permission")!;
    expect(permission.label).toBe("权限");
    expect(permission.choices.map((choice) => choice.label)).toEqual([
      "总是询问",
      "按需询问",
      "永不询问",
    ]);
    expect(permission.choices.map((choice) => choice.value)).toEqual([
      "default",
      "acceptEdits",
      "bypass",
    ]);
    expect(permission.current).toBe("总是询问");
  });

  it("终端组只有一个可选档 → readOnly（不渲染无意义的单一选择器）", () => {
    const view = codexView();
    view.groups![0].tiers = [{ mode: "plan", label: "计划", selectable: true }];
    const mode = projectTerminalModeOptions(view).find((item) => item.key === "mode")!;
    expect(mode.availability).toBe("readOnly");
    expect(mode.reason).toBeTruthy();
  });

  it("ZCode 宿主未提供当前 thought 时，不把目录首档冒充当前值", () => {
    const selection = zcodeSelection();
    selection.thought = null;
    const options = projectZcodeOptions(selection, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    const thought = options.find((item) => item.key === ZCODE_OPTION_KEYS.thought)!;
    expect(thought.current).toBeNull();
    expect(thought.availability).toBe("unavailable");
    expect(thought.reason).toBeTruthy();

    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="ZCode"
        sessionLabel="对照两套布局"
        options={options}
        onApply={vi.fn(async () => [])}
      />
    );
    // 摘要不得把目录首档 high/low 当成当前设置
    const summary = screen.getByTestId("session-options-summary");
    expect(summary).not.toHaveTextContent("high");
    expect(summary).not.toHaveTextContent("low");
  });

  it("ZCode 宿主目录不含当前 model 时，不把目录首模型冒充当前值", () => {
    const selection = zcodeSelection();
    selection.model = "missing-model";
    const options = projectZcodeOptions(selection, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    const model = options.find((item) => item.key === ZCODE_OPTION_KEYS.model)!;
    expect(model.current).toBeNull();
    expect(model.availability).toBe("unavailable");
    expect(model.reason).toBeTruthy();
    // 实际目录里没有当前模型 → 思考档位也无法确认，字段不出现
    expect(options.some((item) => item.key === ZCODE_OPTION_KEYS.thought)).toBe(false);

    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="ZCode"
        sessionLabel="对照两套布局"
        options={options}
        onApply={vi.fn(async () => [])}
      />
    );
    const summary = screen.getByTestId("session-options-summary");
    expect(summary).not.toHaveTextContent("m1");
    expect(summary).not.toHaveTextContent("m2");
  });

  it("C2：ZCode 当前 edit 可显示并切到合法目标，但 edit 自身不可作为目标", () => {
    const selection = zcodeSelection();
    selection.mode = { effectiveMode: "edit" };
    const options = projectZcodeOptions(selection, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    const collaboration = options.find((item) => item.key === ZCODE_OPTION_KEYS.collaboration)!;
    expect(collaboration.current).toBe("自动编辑");
    expect(collaboration.availability).toBe("editable");
    expect(collaboration.choices.map((choice) => choice.value)).not.toContain("edit");
    expect(collaboration.choices.map((choice) => choice.value)).toEqual([
      "plan",
      "build",
      "guarded",
      "yolo",
    ]);

    const blocked = projectZcodeOptions(selection, {
      selectionEnabled: true,
      modeEnabled: false,
      modeReason: "模式写入未证实",
    });
    expect(blocked.find((item) => item.key === ZCODE_OPTION_KEYS.collaboration)!.availability).toBe(
      "unavailable"
    );
  });

  it("工具不支持模式切换 → 不产生任何字段（不占工具带）", () => {
    const view: SessionModeView = {
      tool: "workbuddy",
      current: null,
      currentLabel: null,
      readback: false,
      switchKind: "unsupported",
      structure: "none",
      groups: [],
    };
    expect(projectTerminalModeOptions(view)).toEqual([]);
    expect(projectTerminalModeOptions(null)).toEqual([]);
  });

  it("ZCode 协作模式与 provider/model/thought 分开投影；目录只有一项时只读", () => {
    const selection = zcodeSelection();
    const options = projectZcodeOptions(selection, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    expect(options.map((item) => item.key)).toEqual([
      ZCODE_OPTION_KEYS.collaboration,
      ZCODE_OPTION_KEYS.provider,
      ZCODE_OPTION_KEYS.model,
      ZCODE_OPTION_KEYS.thought,
    ]);
    // 不得出现 codex 的 `mode` / `permission` 键（同名模式不冒充权限）
    expect(options.some((item) => item.key === "mode" || item.key === "permission")).toBe(false);
    const collaboration = options.find((item) => item.key === ZCODE_OPTION_KEYS.collaboration)!;
    expect(collaboration.current).toBe("变更前确认");
    expect(collaboration.availability).toBe("editable");

    const single = zcodeSelection();
    single.models = [{ modelId: "m1", thoughtLevels: ["high"] }];
    single.providers![0].models = single.models;
    const readonlyOptions = projectZcodeOptions(single, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    expect(readonlyOptions.find((item) => item.key === ZCODE_OPTION_KEYS.model)!.availability).toBe(
      "readOnly"
    );
    expect(
      readonlyOptions.find((item) => item.key === ZCODE_OPTION_KEYS.thought)!.availability
    ).toBe("readOnly");
  });

  it("ZCode 能力关闭/连接阻断 → unavailable 且带原因；不发明 provider 分组", () => {
    const selection = zcodeSelection();
    const blocked = projectZcodeOptions(selection, {
      selectionEnabled: false,
      selectionReason: "控制尚未就绪",
      modeEnabled: false,
      modeReason: "模式切换不可用",
    });
    expect(
      blocked
        .filter((item) => item.key !== ZCODE_OPTION_KEYS.collaboration)
        .every((item) => item.availability === "unavailable")
    ).toBe(true);
    expect(
      blocked
        .filter((item) => item.key !== ZCODE_OPTION_KEYS.collaboration)
        .every((item) => item.reason === "控制尚未就绪")
    ).toBe(true);

    const oldPayload = zcodeSelection();
    oldPayload.providers = undefined;
    const options = projectZcodeOptions(oldPayload, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    expect(options.some((item) => item.key === ZCODE_OPTION_KEYS.provider)).toBe(false);
  });
});

describe("SessionOptions：ZCode 关联选择", () => {
  it("更换提供方后模型目录更新，思考强度保留或重新选择", () => {
    const selection = zcodeSelection();
    const initial = {
      [ZCODE_OPTION_KEYS.provider]: "a",
      [ZCODE_OPTION_KEYS.model]: "m1",
      [ZCODE_OPTION_KEYS.thought]: "high",
    };
    // A → B：B 的首个模型 m3 只有 medium → 重新选择
    const providerB = reduceZcodeDraft(selection, initial, ZCODE_OPTION_KEYS.provider, "b");
    expect(providerB.draft[ZCODE_OPTION_KEYS.provider]).toBe("b");
    expect(providerB.draft[ZCODE_OPTION_KEYS.model]).toBe("m3");
    expect(providerB.draft[ZCODE_OPTION_KEYS.thought]).toBe("medium");
    expect(providerB.notice).toBeTruthy();

    // A 内换到 m2（只有 low）→ 重新选择
    const modelLow = reduceZcodeDraft(selection, initial, ZCODE_OPTION_KEYS.model, "m2");
    expect(modelLow.draft[ZCODE_OPTION_KEYS.model]).toBe("m2");
    expect(modelLow.draft[ZCODE_OPTION_KEYS.thought]).toBe("low");

    // B 内换到 m4（含 high）→ 保留原强度
    const onB = {
      [ZCODE_OPTION_KEYS.provider]: "b",
      [ZCODE_OPTION_KEYS.model]: "m3",
      [ZCODE_OPTION_KEYS.thought]: "high",
    };
    const modelKeep = reduceZcodeDraft(selection, onB, ZCODE_OPTION_KEYS.model, "m4");
    expect(modelKeep.draft[ZCODE_OPTION_KEYS.model]).toBe("m4");
    expect(modelKeep.draft[ZCODE_OPTION_KEYS.thought]).toBe("high");
    expect(modelKeep.notice ?? null).toBeNull();
  });

  it("Sheet 中换提供方后，模型/强度下拉立即更新；应用提交一次完整三元组", async () => {
    const selection = zcodeSelection();
    const options = projectZcodeOptions(selection, {
      selectionEnabled: true,
      modeEnabled: true,
    });
    const onApply = vi.fn(async (changes: readonly SessionOptionChange[]) =>
      changes.map<SessionOptionWriteOutcome>((change) => ({
        key: change.key,
        state: "confirmed",
      }))
    );
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="ZCode"
        sessionLabel="对照两套布局"
        options={options}
        reduceDraft={(draft, key, value) => reduceZcodeDraft(selection, draft, key, value)}
        choicesFor={(current, draft) =>
          zcodeChoicesFor(selection, current.key, draft) ?? current.choices
        }
        onApply={onApply}
      />
    );

    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const provider = within(sheet).getByTestId(
      `session-option-select-${ZCODE_OPTION_KEYS.provider}`
    ) as HTMLSelectElement;
    const model = within(sheet).getByTestId(
      `session-option-select-${ZCODE_OPTION_KEYS.model}`
    ) as HTMLSelectElement;
    const thought = within(sheet).getByTestId(
      `session-option-select-${ZCODE_OPTION_KEYS.thought}`
    ) as HTMLSelectElement;
    expect([...model.options].map((item) => item.value)).toEqual(["m1", "m2"]);

    fireEvent.change(provider, { target: { value: "b" } });
    await waitFor(() => expect([...model.options].map((item) => item.value)).toEqual(["m3", "m4"]));
    expect(model.value).toBe("m3");
    expect(thought.value).toBe("medium");

    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(onApply).toHaveBeenCalledTimes(1));
    const changes = onApply.mock.calls[0][0] as readonly SessionOptionChange[];
    expect(new Map(changes.map((change) => [change.key, change.value]))).toEqual(
      new Map([
        [ZCODE_OPTION_KEYS.provider, "b"],
        [ZCODE_OPTION_KEYS.model, "m3"],
        [ZCODE_OPTION_KEYS.thought, "medium"],
      ])
    );
  });

  it("单模型 provider → 多模型 provider：同一 Sheet 内模型/强度可用性随草案重算", async () => {
    const selection: SelectionView = {
      provider: "a",
      model: "m1",
      thought: "low",
      models: [{ modelId: "m1", thoughtLevels: ["high", "low"] }],
      providers: [
        {
          providerId: "a",
          label: "Provider A",
          models: [{ modelId: "m1", thoughtLevels: ["high", "low"] }],
          available: true,
          availabilityKnown: true,
        },
        {
          providerId: "b",
          label: "Provider B",
          models: [
            { modelId: "m3", thoughtLevels: ["medium"] },
            { modelId: "m4", thoughtLevels: ["high", "low"] },
          ],
          available: true,
          availabilityKnown: true,
        },
      ],
      mode: { effectiveMode: "build" },
    };
    const context = { selectionEnabled: true, modeEnabled: true };
    const options = projectZcodeOptions(selection, context);
    const onApply = vi.fn(async (changes: readonly SessionOptionChange[]) =>
      changes.map<SessionOptionWriteOutcome>((change) => ({
        key: change.key,
        state: "confirmed",
      }))
    );
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="ZCode"
        sessionLabel="对照两套布局"
        options={options}
        optionsForDraft={(draft) => projectZcodeOptions(selection, { ...context, draft })}
        reduceDraft={(draft, key, value) => reduceZcodeDraft(selection, draft, key, value)}
        onApply={onApply}
      />
    );

    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    // 当前 provider 只有 1 个模型 → 模型字段只读
    expect(
      within(sheet).queryByTestId(`session-option-select-${ZCODE_OPTION_KEYS.model}`)
    ).toBeNull();
    expect(
      within(sheet).getByTestId(`session-option-readonly-${ZCODE_OPTION_KEYS.model}`)
    ).toHaveTextContent("m1");
    expect(
      (
        within(sheet).getByTestId(
          `session-option-select-${ZCODE_OPTION_KEYS.thought}`
        ) as HTMLSelectElement
      ).value
    ).toBe("low");

    const provider = within(sheet).getByTestId(
      `session-option-select-${ZCODE_OPTION_KEYS.provider}`
    ) as HTMLSelectElement;
    fireEvent.change(provider, { target: { value: "b" } });

    const model = (await within(sheet).findByTestId(
      `session-option-select-${ZCODE_OPTION_KEYS.model}`
    )) as HTMLSelectElement;
    expect([...model.options].map((item) => item.value)).toEqual(["m3", "m4"]);
    expect(model.value).toBe("m3");
    // 新 provider 首个模型只有 1 个强度 → 强度字段变为只读，目录值已更新
    expect(
      within(sheet).queryByTestId(`session-option-select-${ZCODE_OPTION_KEYS.thought}`)
    ).toBeNull();
    expect(
      within(sheet).getByTestId(`session-option-readonly-${ZCODE_OPTION_KEYS.thought}`)
    ).toHaveTextContent("medium");

    fireEvent.change(model, { target: { value: "m4" } });
    const thought = (await within(sheet).findByTestId(
      `session-option-select-${ZCODE_OPTION_KEYS.thought}`
    )) as HTMLSelectElement;
    expect([...thought.options].map((item) => item.value)).toEqual(["high", "low"]);
    expect(thought.value).toBe("high");

    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(onApply).toHaveBeenCalledTimes(1));
    const changes = onApply.mock.calls[0][0] as readonly SessionOptionChange[];
    expect(new Map(changes.map((change) => [change.key, change.value]))).toEqual(
      new Map([
        [ZCODE_OPTION_KEYS.provider, "b"],
        [ZCODE_OPTION_KEYS.model, "m4"],
        [ZCODE_OPTION_KEYS.thought, "high"],
      ])
    );
  });
});

describe("SessionOptions：工具带与 Sheet", () => {
  it("四类可用性：只读无选择器、未支持项不占工具带也不进面板", async () => {
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={fourStateOptions()}
        onApply={vi.fn(async () => [])}
      />
    );

    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划");
    // 唯一触发器：摘要只有一份；只读/不可用的值不占常驻空间，进 Sheet 查看。
    expect(screen.getAllByTestId("session-options-summary")).toHaveLength(1);
    expect(screen.queryByText("未支持字段")).toBeNull();
    expect(screen.queryByTestId("session-option-readonly-unsupported")).toBeNull();
    expect(screen.queryByTestId("session-option-unavailable-unsupported")).toBeNull();

    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).getByTestId("session-option-select-mode")).toBeVisible();
    expect(within(sheet).queryByTestId("session-option-select-legacy")).toBeNull();
    expect(within(sheet).getByTestId("session-option-readonly-legacy")).toHaveTextContent("仅展示");
    expect(within(sheet).getByTestId("session-option-unavailable-permission")).toHaveTextContent(
      "终端有待答的问题"
    );
    expect(within(sheet).getByTestId("session-option-unavailable-permission")).toHaveAttribute(
      "title",
      "终端有待答的问题"
    );
    expect(within(sheet).queryByTestId("session-option-select-unsupported")).toBeNull();
    expect(within(sheet).queryByText("未支持字段")).toBeNull();
  });

  it("Codex 模式与权限分别标记：一次应用只提交被改动的字段", async () => {
    const onApply = vi.fn(async (changes: readonly SessionOptionChange[]) =>
      changes.map<SessionOptionWriteOutcome>((change) => ({
        key: change.key,
        state: "confirmed",
      }))
    );
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={projectTerminalModeOptions(codexView())}
        onApply={onApply}
      />
    );

    fireEvent.click(screen.getByTestId("session-options-summary"));
    let sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(onApply).toHaveBeenCalledTimes(1));
    expect(onApply.mock.calls[0][0]).toEqual([{ key: "mode", value: "default" }]);

    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    fireEvent.click(screen.getByTestId("session-options-summary"));
    sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "acceptEdits" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(onApply).toHaveBeenCalledTimes(2));
    expect(onApply.mock.calls[1][0]).toEqual([{ key: "permission", value: "acceptEdits" }]);
  });

  it("放宽权限：先二次确认，文案点名会话与放宽内容；确认前零写入", async () => {
    const onApply = vi.fn(async (changes: readonly SessionOptionChange[]) =>
      changes.map<SessionOptionWriteOutcome>((change) => ({
        key: change.key,
        state: "confirmed",
      }))
    );
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={projectTerminalModeOptions(codexView())}
        onApply={onApply}
      />
    );

    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "bypass" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    const confirm = await within(sheet).findByTestId("session-options-widen-confirm");
    expect(onApply).not.toHaveBeenCalled();
    expect(confirm).toHaveTextContent("修复登录");
    expect(confirm).toHaveTextContent("权限");
    expect(confirm).toHaveTextContent("完全信任");
    // 二次确认出现时焦点进入确认块
    expect(document.activeElement).toBe(confirm);

    fireEvent.click(within(confirm).getByTestId("session-options-widen-confirm-yes"));
    await waitFor(() => expect(onApply).toHaveBeenCalledTimes(1));
    expect(onApply.mock.calls[0][0]).toEqual([{ key: "permission", value: "bypass" }]);
  });

  it("取消放宽确认后焦点回到权限字段控件，而不是掉到 body", async () => {
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={projectTerminalModeOptions(codexView())}
        onApply={vi.fn(async () => [])}
      />
    );
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const permissionSelect = within(sheet).getByTestId(
      "session-option-select-permission"
    ) as HTMLSelectElement;
    fireEvent.change(permissionSelect, { target: { value: "bypass" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-widen-confirm");

    fireEvent.click(within(sheet).getByTestId("session-options-widen-confirm-no"));
    await waitFor(() =>
      expect(within(sheet).queryByTestId("session-options-widen-confirm")).toBeNull()
    );
    expect(document.activeElement).toBe(permissionSelect);
  });

  it("写入未知：保留最后已知值，显示未知状态并提供重新核对", async () => {
    const onApply = vi.fn(async (changes: readonly SessionOptionChange[]) =>
      changes.map<SessionOptionWriteOutcome>((change) => ({
        key: change.key,
        state: "unknown" as const,
      }))
    );
    const onRecheck = vi.fn(async () => {});
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={projectTerminalModeOptions(codexView())}
        onApply={onApply}
        onRecheck={onRecheck}
      />
    );

    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    const status = await within(sheet).findByTestId("session-options-status");
    expect(status).toHaveTextContent("结果未知");
    // 字段级未知态用中性色，不再渲染成失败的红字
    const fieldUnknown = sheet.querySelector('[data-field-state="unknown"]');
    expect(fieldUnknown).not.toBeNull();
    expect(fieldUnknown!.className).not.toContain("rose");
    expect(fieldUnknown!.className).toContain("mut");
    // 面板字段回退到已知真实值
    expect(
      (within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement).value
    ).toBe("plan");
    const recheck = within(sheet).getByTestId("session-options-recheck");
    fireEvent.click(recheck);
    await waitFor(() => expect(onRecheck).toHaveBeenCalledTimes(1));
  });

  it("旧会话迟到回执不得贴到新会话", async () => {
    const pending = deferred<readonly SessionOptionWriteOutcome[]>();
    const onApply = vi.fn(() => pending.promise);
    const firstOptions = projectTerminalModeOptions(codexView());
    const { rerender } = render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="旧会话"
        options={firstOptions}
        onApply={onApply}
      />
    );
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    rerender(
      <SessionOptionsSlot
        sessionId={SID_2}
        toolLabel="Codex"
        sessionLabel="新会话"
        options={projectTerminalModeOptions(codexView({ modeCurrent: "default" }))}
        onApply={onApply}
      />
    );
    await flush();
    // 旧面板随会话切换关闭
    expect(screen.queryByTestId("session-options-sheet")).toBeNull();
    await act(async () => {
      pending.resolve([{ key: "mode", state: "confirmed" }]);
    });
    await flush();
    expect(screen.queryByTestId("session-options-status")).toBeNull();
    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("操作");
  });

  it("打开/取消面板把焦点移到面板并归还触发点；草稿与队列不受影响", async () => {
    function Harness() {
      const [draft, setDraft] = useState("未发送的草稿");
      const queue = useRef(["排队中的一条"]).current;
      return (
        <div>
          <textarea
            data-testid="harness-draft"
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
          />
          <span data-testid="harness-queue">{queue.length}</span>
          <SessionOptionsSlot
            sessionId={SID}
            toolLabel="Codex"
            sessionLabel="修复登录"
            options={fourStateOptions()}
            onApply={vi.fn(async () => [])}
          />
        </div>
      );
    }
    render(createElement(Harness));
    const trigger = screen.getByTestId("session-options-summary");
    trigger.focus();
    fireEvent.click(trigger);
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(sheet.contains(document.activeElement)).toBe(true);

    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    await waitFor(() => expect(screen.queryByTestId("session-options-sheet")).toBeNull());
    expect(document.activeElement).toBe(trigger);
    expect((screen.getByTestId("harness-draft") as HTMLTextAreaElement).value).toBe("未发送的草稿");
    expect(screen.getByTestId("harness-queue")).toHaveTextContent("1");
  });

  it("Escape 关闭面板并把焦点还给触发点", async () => {
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={fourStateOptions()}
        onApply={vi.fn(async () => [])}
      />
    );
    const trigger = screen.getByTestId("session-options-summary");
    trigger.focus();
    fireEvent.click(trigger);
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(sheet.contains(document.activeElement)).toBe(true);

    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("session-options-sheet")).toBeNull());
    expect(document.activeElement).toBe(trigger);
  });

  it("面板容器聚焦时 Shift+Tab 回到最后一个可聚焦控件（焦点陷阱）", async () => {
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={fourStateOptions()}
        onApply={vi.fn(async () => [])}
      />
    );
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    // 摘要打开时无指定字段 → 焦点落在对话框容器
    expect(document.activeElement).toBe(sheet);

    fireEvent.keyDown(document, { key: "Tab", shiftKey: true });
    expect(document.activeElement).not.toBe(sheet);
    expect(sheet.contains(document.activeElement)).toBe(true);
  });

  it("没有可编辑字段时仍可打开面板查看只读/不可用原因", async () => {
    const options = fourStateOptions().filter((item) => item.availability !== "editable");
    render(
      <SessionOptionsSlot
        sessionId={SID}
        toolLabel="Codex"
        sessionLabel="修复登录"
        options={options}
        onApply={vi.fn(async () => [])}
      />
    );
    // UI-3：没有可编辑字段时摘要仍是唯一触发器（只读/不可用的原因进面板看）。
    expect(screen.queryByTestId("session-options-wide")).toBeNull();
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(sheet).toBeVisible();
    expect(within(sheet).getByTestId("session-option-readonly-legacy")).toBeVisible();
  });
});

// ==== 终端适配器：权威重读、未知 vs 明确失败（T08 fix round 1）====
describe("SessionOptions：终端适配器", () => {
  it("打开面板时重拉 /session-mode，并把变更后的当前值反映到摘要", async () => {
    let modeGets = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        return json({ status: "key_sent", verified: true, hint: "已切换" });
      }
      if (url.includes("/session-mode")) {
        modeGets += 1;
        return json(codexView({ modeCurrent: modeGets === 1 ? "plan" : "default" }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
      />
    );
    expect(await screen.findByTestId("session-options-summary")).toHaveTextContent("计划");
    expect(modeGets).toBe(1);

    fireEvent.click(screen.getByTestId("session-options-summary"));
    await waitFor(() => expect(modeGets).toBe(2));
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary")).toHaveTextContent("操作")
    );
  });

  it("refetch 返回宿主新值 B 时重播未动过的草案；用户选 C 后只发送 C", async () => {
    const secondRead = deferred<Response>();
    let modeGets = 0;
    const switchBodies: Array<Record<string, unknown>> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        switchBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
        return json({ status: "key_sent", verified: true, hint: "已切换" });
      }
      if (url.includes("/session-mode")) {
        modeGets += 1;
        if (modeGets === 1) return json(codexView({ permissionCurrent: "readOnly" }));
        if (modeGets === 2) return secondRead.promise;
        return json(codexView({ permissionCurrent: "default" }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
      />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    await waitFor(() => expect(modeGets).toBe(2));
    // 重读在途：不允许用旧草案 Apply
    const beforeRefetch = within(sheet).getByTestId(
      "session-option-select-permission"
    ) as HTMLSelectElement;
    expect(beforeRefetch).toBeDisabled();
    expect(beforeRefetch.value).toBe("readOnly");
    expect(within(sheet).getByTestId("session-options-apply")).toBeDisabled();

    await act(async () => {
      secondRead.resolve(json(codexView({ permissionCurrent: "default" })));
    });
    // 宿主已从 A(readOnly) 变成 B(default)：草案重播为 B，不是 A
    await waitFor(() =>
      expect(
        (within(sheet).getByTestId("session-option-select-permission") as HTMLSelectElement).value
      ).toBe("default")
    );
    expect(
      (within(sheet).getByTestId("session-option-select-permission") as HTMLSelectElement).disabled
    ).toBe(false);
    // 未动过的字段 = 无变更，Apply 不会把 B 改回 A
    expect(within(sheet).getByTestId("session-options-apply")).toBeDisabled();

    // 用户主动选 C(acceptEdits) → 只发送 C
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "acceptEdits" },
    });
    expect(within(sheet).getByTestId("session-options-apply")).not.toBeDisabled();
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(switchBodies).toHaveLength(1));
    expect(switchBodies[0]).toMatchObject({
      sessionId: SID,
      target: "acceptEdits",
      group: "permission",
    });
    expect(switchBodies.some((body) => body.target === "readOnly")).toBe(false);
  });

  it("网络层错误（可能已送达）→ 结果未知，不显示为修改失败", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) throw new TypeError("network down");
      if (url.includes("/session-mode")) return json(codexView());
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
      />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    const status = await within(sheet).findByTestId("session-options-status");
    expect(status).toHaveTextContent("结果未知");
    expect(status).not.toHaveTextContent("修改失败");
    // 结果未知时保留用户选择，明确核对之前不得再次提交。
    expect
      .soft((within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement).value)
      .toBe("default");
    const switchCalls = () =>
      fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-mode/switch"));
    expect(switchCalls()).toHaveLength(1);
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await flush();
    expect(switchCalls()).toHaveLength(1);
  });

  it("后端明确 409 拒绝 → 修改失败并显示原因", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        return new Response(
          JSON.stringify({ error: "blocked_by_dialog", reason: "终端有待决对话框" }),
          { status: 409 }
        );
      }
      if (url.includes("/session-mode")) return json(codexView());
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
      />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    const status = await within(sheet).findByTestId("session-options-status");
    expect(status).toHaveTextContent("修改失败");
    expect(status).toHaveTextContent("终端有待决对话框");
  });

  it("F09：可用性上报——有可等价编辑选项 true，disabled/无选项 false", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode")) return json(codexView());
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    const seen: boolean[] = [];
    const first = render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
        onAvailabilityChange={(available) => seen.push(available)}
      />
    );
    await screen.findByTestId("session-options-summary");
    expect(seen.at(-1)).toBe(true);
    first.unmount();

    // disabled（App 形态）：不上报加载中，直接 false
    const disabledSeen: boolean[] = [];
    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
        disabled
        onAvailabilityChange={(available) => disabledSeen.push(available)}
      />
    );
    await waitFor(() => expect(disabledSeen.at(-1)).toBe(false));
  });

  it("切档写后复位警告在最终 GET 确认后仍显示", async () => {
    let sent = false;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          sent = true;
          return json({ status: "key_sent", verified: true, releaseWarning: "reset failed" });
        }
        if (url.includes("/session-mode")) {
          const view = opencodeSingleAxis();
          if (sent) {
            view.current = "plan";
            view.currentLabel = "计划";
            view.groups![0].current = "plan";
            view.groups![0].currentLabel = "计划";
            view.groups![0].currentSource = "screen";
          }
          return json(view);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID, agentType: "opencode", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    fireEvent.click(await screen.findByTestId("session-option-step-mode"));
    await waitFor(() =>
      expect(screen.getByTestId("session-options-status")).toHaveTextContent(
        i18n.t("mobile.mode.releaseWarning")
      )
    );
  });

  it("UI-3：step（shift+tab 单步）在同一 Sheet 内以「切换模式」动作呈现，不伪装成目标档下拉", async () => {
    let switchCalls = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        switchCalls += 1;
        return json({ status: "key_sent", verified: true });
      }
      if (url.includes("/session-mode")) return json(opencodeSingleAxis());
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    const seen: boolean[] = [];
    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "opencode", pid: 4242 }}
        onAvailabilityChange={(available) => seen.push(available)}
      />
    );
    // 单一入口：摘要出现并把可用性上报 true（不再退场让 ModeBar 成为第二入口）
    await waitFor(() => expect(seen.at(-1)).toBe(true));
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    // 真实动作语义：没有目标档下拉，只有一次「切换模式」（下一档）动作。
    expect(within(sheet).queryByTestId("session-option-select-mode")).toBeNull();
    const step = within(sheet).getByTestId("session-option-step-mode");
    expect(step).toHaveTextContent("切换模式");
    // 打开/取消零 POST。
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    await waitFor(() => expect(screen.queryByTestId("session-options-sheet")).toBeNull());
    expect(switchCalls).toBe(0);
    // 显式点击动作才发一次写请求，目标值固定为「下一档」语义的 default。
    fireEvent.click(screen.getByTestId("session-options-summary"));
    fireEvent.click(await screen.findByTestId("session-option-step-mode"));
    await waitFor(() => expect(switchCalls).toBe(1));
    const body = JSON.parse(
      String(
        fetchMock.mock.calls.find((call) => String(call[0]).includes("/session-mode/switch"))?.[1]
          ?.body ?? "{}"
      )
    );
    expect(body.target).toBe("default");
    expect(body.group).toBe("mode");
  });

  it("P1 修正：OpenCode 当前档未知（来源 'null'）→ 允许一次相对动作，回读不谎报成功", async () => {
    const view = withUnknownMode(opencodeSingleAxis());
    let switchCalls = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchCalls += 1;
          return json({ status: "key_sent", verified: false });
        }
        if (url.includes("/session-mode")) {
          gets += 1;
          return json(view);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "opencode", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    fireEvent.click(await screen.findByTestId("session-option-step-mode"));

    // 写前权威重读已完成（首读 + 写前读）
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    // **新政策**（P1 复审）：opencode 模式轴选项集不含扩权档 → 未知档允许一次
    // 相对动作（不推定目标档）；返回未验证 → 不得显示已生效，须保留核对入口。
    await waitFor(() => expect(switchCalls).toBe(1));
    await act(async () => {});
    const status = await within(screen.getByTestId("session-options-sheet")).findByTestId(
      "session-options-status"
    );
    expect(status.textContent ?? "").not.toBe("");
    expect(
      within(screen.getByTestId("session-options-sheet")).getByTestId("session-option-step-mode")
    ).toBeEnabled();
  });

  it("P1 修正：写前锁内重读由已知降为未知 → 仍允许一次相对动作（不推定目标）", async () => {
    const known = opencodeSingleAxis();
    const unknown = withUnknownMode(opencodeSingleAxis());
    let switchCalls = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchCalls += 1;
          return json({ status: "key_sent", verified: false });
        }
        if (url.includes("/session-mode")) {
          gets += 1;
          // 首读（面板）为已知；写前锁内重读降为未知。
          return json(gets === 1 ? known : unknown);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "opencode", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.click(within(sheet).getByTestId("session-option-step-mode"));

    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    // 写前基线未知但动作仍安全（选项集无扩权档）→ 一次相对动作，不谎报成功。
    await waitFor(() => expect(switchCalls).toBe(1));
    await act(async () => {});
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
  });

  it("C1 修正：step 组无扩权档且来源权威但当前未知 → 允许一次相对动作（P1 不误锁）", async () => {
    // 与「来源 unknown 一律零写」区分：来源权威（screen）但值未知（如工具无模式
    // 回显）时，opencode/kimi 的 step 轴在选项集不含 bypass/完全信任时允许一次
    // 相对动作——与后端同一政策（不推定目标档，回读 unknown 策略不谎报成功）。
    const view = opencodeSingleAxis();
    view.current = null;
    view.currentLabel = null;
    const mode = view.groups![0];
    mode.current = null;
    mode.currentLabel = null;
    // **真实后端形态**：读不到档时来源恒为 'null'（screen 只用于读到值时）；
    // 本用例必须走生产可达路径，否则只是不可达假体。
    mode.currentSource = "null";
    let switchBodies: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          return json({ status: "key_sent", verified: false });
        }
        if (url.includes("/session-mode")) return json(view);
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "opencode", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.click(within(sheet).getByTestId("session-option-step-mode"));
    await waitFor(() => expect(switchBodies).toHaveLength(1));
    expect(switchBodies[0]).toMatchObject({ group: "mode", target: "default" });
    switchBodies = [];
  });

  it("C1：已知档相对动作回读仍是原档时不得虚报已生效", async () => {
    const view = opencodeSingleAxis();
    let switchCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchCalls += 1;
          return json({ status: "key_sent", verified: false });
        }
        if (url.includes("/session-mode")) return json(view);
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "opencode", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.click(within(sheet).getByTestId("session-option-step-mode"));

    await waitFor(() => expect(switchCalls).toBe(1));
    await waitFor(() =>
      expect(
        sheet
          .querySelector('[data-option-key="mode"] [data-field-state]')
          ?.getAttribute("data-field-state")
      ).toBe("unknown")
    );
    expect(switchCalls).toBe(1);
  });

  it("C1：Kimi 未知档保留 /plan on 直达，一次写入后按实际目标回读", async () => {
    const view = withUnknownMode(kimiTwoAxis());
    let switched = false;
    const switchBodies: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          switched = true;
          return json({ status: "key_sent", verified: false });
        }
        if (url.includes("/session-mode")) {
          if (!switched) return json(view);
          const observed = kimiTwoAxis();
          observed.current = "plan";
          observed.currentLabel = "计划";
          observed.groups![0].current = "plan";
          observed.groups![0].currentLabel = "计划";
          observed.groups![0].currentSource = "screen";
          return json(observed);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "kimi", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "plan" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    await waitFor(() => expect(switchBodies).toHaveLength(1));
    expect(switchBodies[0]).toMatchObject({ group: "mode", target: "plan" });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划")
    );
    expect(switchBodies).toHaveLength(1);
  });

  it("Claude 从计划切到完全信任前须确认，并携带起始和目标档", async () => {
    const view = opencodeSingleAxis();
    view.tool = "claude";
    view.current = "plan";
    view.currentLabel = "计划";
    view.groups![0].current = "plan";
    view.groups![0].currentLabel = "计划";
    view.groups![0].currentSource = "screen";
    view.groups![0].tiers = [
      { mode: "acceptEdits", label: "接受编辑", selectable: true },
      { mode: "plan", label: "计划", selectable: true },
      { mode: "bypass", label: "完全信任", selectable: true },
      { mode: "default", label: "默认", selectable: true },
    ];
    const bodies: Record<string, unknown>[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).includes("/session-mode/switch")) {
          bodies.push(JSON.parse(String(init?.body)));
          return json({ status: "key_sent", verified: false });
        }
        return json(view);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID, agentType: "claude", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    fireEvent.click(await screen.findByTestId("session-option-step-mode"));
    expect(await screen.findByTestId("session-options-widen-confirm")).toBeVisible();
    expect(bodies).toHaveLength(0);
    fireEvent.click(screen.getByTestId("session-options-widen-confirm-yes"));
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toMatchObject({
      sessionId: SID,
      target: "bypass",
      expectedCurrent: "plan",
      confirmWiden: true,
    });
  });

  it("C1：Claude 未知档不渲染步进写入口，打开面板零写", async () => {
    const view = withUnknownMode(opencodeSingleAxis());
    view.tool = "claude";
    view.groups![0].tiers = [
      { mode: "acceptEdits", label: "接受编辑", selectable: true },
      { mode: "plan", label: "计划", selectable: true },
      { mode: "bypass", label: "完全信任", selectable: true },
      { mode: "default", label: "默认", selectable: true },
    ];
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        throw new Error("Claude unknown current must not write");
      }
      if (url.includes("/session-mode")) return json(view);
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<TerminalSessionOptions session={{ id: SID, agentType: "claude", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).getByTestId("session-option-unavailable-mode")).toBeVisible();
    expect(within(sheet).queryByTestId("session-option-step-mode")).toBeNull();
    expect(fetchMock.mock.calls.some((call) => String(call[0]).includes("/switch"))).toBe(false);
  });

  it("UI-3：只读载荷仍由同一 Sheet 呈现（只读值不占常驻空间，未知不屏蔽其他字段）", async () => {
    let switchCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchCalls += 1;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          return json({
            tool: "claude",
            current: "default",
            currentLabel: "默认",
            readback: true,
            switchKind: "slashCommand",
            structure: "singleAxis",
            groups: [
              {
                id: "mode",
                label: "模式",
                step: false,
                readback: true,
                layout: "tiers",
                current: "default",
                currentLabel: "默认",
                tiers: [{ mode: "default", label: "默认", selectable: true }],
                legacy: [],
              },
            ],
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    const seen: boolean[] = [];
    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "claude", pid: 4242 }}
        onAvailabilityChange={(available) => seen.push(available)}
      />
    );
    await waitFor(() => expect(seen.at(-1)).toBe(true));
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).getByTestId("session-option-readonly-mode")).toHaveTextContent("默认");
    expect(within(sheet).queryByTestId("session-option-select-mode")).toBeNull();
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    expect(switchCalls).toBe(0);
  });

  it("UI-3：toggle（翻转）在同一 Sheet 内以两态切换呈现，当前档高亮、点另一档才提交", async () => {
    let switchCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchCalls += 1;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          return json({
            tool: "codex",
            current: "plan",
            currentLabel: "计划",
            readback: true,
            switchKind: "slashCommand",
            structure: "twoAxis",
            groups: [
              {
                id: "mode",
                label: "模式",
                step: false,
                readback: true,
                layout: "toggle",
                current: "plan",
                currentLabel: "计划",
                tiers: [
                  { mode: "default", label: "操作", selectable: true },
                  { mode: "plan", label: "计划", selectable: true },
                ],
                legacy: [],
              },
            ],
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    const seen: boolean[] = [];
    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242 }}
        onAvailabilityChange={(available) => seen.push(available)}
      />
    );
    await waitFor(() => expect(seen.at(-1)).toBe(true));
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).queryByTestId("session-option-select-mode")).toBeNull();
    expect(
      within(sheet).getByTestId("session-option-toggle-mode-plan").getAttribute("aria-checked")
    ).toBe("true");
    expect(
      within(sheet).getByTestId("session-option-toggle-mode-default").getAttribute("aria-checked")
    ).toBe("false");
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    expect(switchCalls).toBe(0);

    fireEvent.click(screen.getByTestId("session-options-summary"));
    fireEvent.click(await screen.findByTestId("session-option-toggle-mode-default"));
    fireEvent.click(
      within(screen.getByTestId("session-options-sheet")).getByTestId("session-options-apply")
    );
    await waitFor(() => expect(switchCalls).toBe(1));
  });

  it("F09：picker（官方直选）保留资格——有可编辑目标时上报 true 并渲染摘要", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode")) {
          return json({
            tool: "codex",
            current: "default",
            currentLabel: "默认",
            readback: true,
            switchKind: "slashCommand",
            structure: "singleAxis",
            groups: [
              {
                id: "permission",
                label: "权限",
                step: false,
                readback: true,
                layout: "picker",
                current: "default",
                currentLabel: "默认",
                tiers: [
                  { mode: "readOnly", label: "只读", selectable: true },
                  { mode: "default", label: "默认", selectable: true },
                  { mode: "acceptEdits", label: "自动审批", selectable: true },
                  { mode: "bypass", label: "完全信任", selectable: true },
                ],
                legacy: [],
              },
            ],
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    const seen: boolean[] = [];
    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242 }}
        onAvailabilityChange={(available) => seen.push(available)}
      />
    );
    await screen.findByTestId("session-options-summary");
    expect(seen.at(-1)).toBe(true);
  });

  it("F09：/session-mode 无可用机制（structure=none）→ 上报 false", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode")) {
          return json({
            tool: "zcode",
            current: null,
            currentLabel: null,
            readback: false,
            switchKind: "unsupported",
            structure: "none",
            groups: [],
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    const seen: boolean[] = [];
    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "zcode", pid: 4242 }}
        onAvailabilityChange={(available) => seen.push(available)}
      />
    );
    await waitFor(() => expect(seen.at(-1)).toBe(false));
    // Task 13：unsupported 仍上报不可用（不占工具带），但必须保留手动重读入口，
    // 否则 Sheet 整体隐藏后用户无法恢复（旧断言「完全不渲染」已与新要求冲突）。
    const degraded = await screen.findByTestId("session-options");
    expect(degraded.getAttribute("data-degraded-kind")).toBe("unsupported");
    fireEvent.click(screen.getByTestId("session-options-summary"));
    expect(await screen.findByTestId("session-options-mode-degraded-hint")).toHaveTextContent(
      "宿主不支持"
    );
    expect(screen.getByTestId("session-options-mode-recheck")).toBeTruthy();
  });

  it("终端写入错误分类：网络/5xx 为未知，明确拒绝为失败", () => {
    expect(classifyTerminalModeWriteError(new ApiError(null, "network down"))).toBe("unknown");
    expect(classifyTerminalModeWriteError(new ApiError(503, "server error"))).toBe("unknown");
    expect(
      classifyTerminalModeWriteError(
        new ApiError(409, "blocked", { error: "blocked_by_dialog", reason: "终端有待决对话框" })
      )
    ).toBe("failed");
    expect(
      classifyTerminalModeWriteError(
        new ApiError(409, "held", { error: "macos_interaction_read_only" })
      )
    ).toBe("failed");
    expect(classifyTerminalModeWriteError(new TypeError("unexpected"))).toBe("unknown");
  });
});

// ==== 320px 输入区集成：附件｜摘要｜主位仍在同一行，且开关选项零发送/入队/终止 ====
interface ComposerRoutes {
  queue?: Array<Record<string, unknown>>;
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function installComposerFetch(routes: ComposerRoutes) {
  // C08：宿主侧模式会随成功 switch 变化——终态回读必须读到新值才算确认
  // （旧夹具固定返回 plan，使第一次 Apply 成为「非空却错配」，与 §9 冲突）。
  let hostMode: "plan" | "default" = "plan";
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/m/api/v1/channel")) {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    if (url.includes("/session-send-info")) {
      return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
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
    if (url.includes("/session-question")) {
      return json({ available: false, questions: [] });
    }
    if (url.includes("/session-mode/switch")) {
      const body = JSON.parse(String(init?.body ?? "{}")) as {
        group?: string;
        target?: string;
      };
      if (body.group === "mode" && (body.target === "plan" || body.target === "default")) {
        hostMode = body.target;
      }
      return json({ status: "key_sent", verified: true, hint: "已切换" });
    }
    if (url.includes("/session-mode")) {
      return json(codexView({ modeCurrent: hostMode, permissionCurrent: "bypass" }));
    }
    if (url.includes("/session-send")) {
      return json({ status: "delivered" });
    }
    if (url.includes("/session-queue")) {
      return json({ hostId: "test-host", items: routes.queue ?? [] });
    }
    if (url.includes("/codex/turn/interrupt")) {
      return json({ ok: true, uncertain: false, interruptedTurnId: "turn-A" });
    }
    throw new Error(`unexpected fetch: ${url} ${init?.method ?? "GET"}`);
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

describe("R10 会话选项共享写门与有序回读", () => {
  it("W2 active 时 revision0 的迟到 GET 不得覆盖 W1 已确认值", () => {
    resetSessionOptionOperationsForTests();
    const channel = TERMINAL_MODE_OPERATION_CHANNEL;
    const oldRead = beginSessionOptionRead(SID, channel); // revision0 的旧 GET

    const w1 = beginSessionOptionOperation(SID, channel);
    expect(w1).not.toBeNull();
    if (w1 === null) throw new Error("W1 必须取得 owner");
    const ownerRead = beginSessionOptionRead(SID, channel, w1);
    const currentEntryRead = beginSessionOptionRead(SID, channel);
    // owner 自己的写后读、以及写在途时按当前 revision 发起的新入口读都可落地。
    expect(shouldAcceptSessionOptionRead(ownerRead)).toBe(true);
    expect(shouldAcceptSessionOptionRead(currentEntryRead)).toBe(true);
    // 工具带首读若在本代写开始后才返回，仍可完成首次接管；写结束后则不能再倒填。
    expect(shouldAcceptSessionOptionRead(oldRead)).toBe(true);
    finishSessionOptionOperation(w1);
    expect(shouldAcceptSessionOptionRead(oldRead)).toBe(false);
    expect(shouldAcceptSessionOptionRead(ownerRead)).toBe(true);

    const w2 = beginSessionOptionOperation(SID, channel);
    expect(w2).not.toBeNull();
    if (w2 === null) throw new Error("W2 必须取得 owner");
    expect(beginSessionOptionOperation(SID, channel)).toBeNull();
    // W2 active 不能再让旧 revision 绕过检查：G/W1 写后读都属于过期票。
    expect(shouldAcceptSessionOptionRead(oldRead)).toBe(false);
    expect(shouldAcceptSessionOptionRead(ownerRead)).toBe(false);
    // 当前 W2 revision 的新入口读不受该修复影响。
    expect(shouldAcceptSessionOptionRead(beginSessionOptionRead(SID, channel))).toBe(true);
    finishSessionOptionOperation(w2);
  });

  it("旧 ModeBar 写未返回时，新 SessionOptions 的第二写请求必须为零", async () => {
    const gate = deferred<Response>();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) return gate.promise;
      if (url.includes("/session-mode")) return json(codexView());
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(
      <>
        <ModeBar session={{ id: SID, agentType: "codex", pid: 4242 }} />
        <TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />
      </>
    );
    const oldWrite = await screen.findByTestId("mode-switch-permission-acceptEdits");
    await screen.findByTestId("session-options-summary");
    fireEvent.click(oldWrite);
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-mode/switch")).length
      ).toBe(1)
    );
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await act(async () => {});
    expect(
      fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-mode/switch")).length
    ).toBe(1);
    await act(async () => {
      gate.resolve(json({ status: "key_sent", verified: true }));
    });
  });

  it("老 GET 晚于新写确认返回，不得把权限新值覆盖成旧值", async () => {
    const oldGet = deferred<Response>();
    let getCount = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        return json({ status: "key_sent", verified: true });
      }
      if (url.includes("/session-mode")) {
        getCount += 1;
        if (getCount === 3) return oldGet.promise;
        return json(codexView({ permissionCurrent: "acceptEdits" }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(
      <>
        <ModeBar session={{ id: SID, agentType: "codex", pid: 4242 }} />
        <TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />
      </>
    );
    await screen.findByTestId("mode-switch-permission-acceptEdits");
    await screen.findByTestId("session-options-summary");
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    await waitFor(() => expect(getCount).toBe(3));
    fireEvent.click(screen.getByTestId("mode-switch-permission-acceptEdits"));
    await waitFor(() =>
      expect(screen.getByTestId("mode-switch-permission-acceptEdits")).toHaveAttribute(
        "data-current",
        "true"
      )
    );
    await act(async () => {
      oldGet.resolve(json(codexView({ permissionCurrent: "default" })));
    });
    await waitFor(() =>
      expect(
        (within(sheet).getByTestId("session-option-select-permission") as HTMLSelectElement).value
      ).toBe("acceptEdits")
    );
  });

  it("相同文案的两次成功使用不同 operationId，分别可触发一次写后读", async () => {
    const receipts: Array<{ kind: string; text: string; operationId?: number }> = [];
    let permission: "default" | "acceptEdits" = "default";
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        return json({ status: "key_sent", verified: true, hint: "same-success" });
      }
      if (url.includes("/session-mode")) {
        return json(codexView({ permissionCurrent: permission }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(
      <ModeBar
        session={{ id: SID, agentType: "codex", pid: 4242 }}
        onReceiptChange={(receipt) => {
          if (receipt !== null) receipts.push(receipt);
        }}
      />
    );
    const first = await screen.findByTestId("mode-switch-permission-acceptEdits");
    permission = "acceptEdits";
    fireEvent.click(first);
    await waitFor(() => expect(receipts).toHaveLength(1));
    const second = screen.getByTestId("mode-switch-permission-default");
    permission = "default";
    fireEvent.click(second);
    await waitFor(() => expect(receipts).toHaveLength(2));
    expect(receipts[0].text).toBe("same-success");
    expect(receipts[1].text).toBe("same-success");
    expect(receipts[0].operationId).toEqual(expect.any(Number));
    expect(receipts[1].operationId).toEqual(expect.any(Number));
    expect(receipts[1].operationId).not.toBe(receipts[0].operationId);
  });
});

describe("SessionOptions：320px 输入区", () => {
  beforeEach(() => {
    Object.defineProperty(window, "innerWidth", { value: 320, configurable: true });
  });

  it("附件、选项摘要与唯一主位同排；摘要优先模式并提示放宽权限", async () => {
    installComposerFetch({
      queue: [
        {
          id: 7,
          content: "排队中的一条 [mobile 测试机]",
          enqueuedAt: 1000,
          position: 1,
        },
      ],
    });
    render(
      <MessageComposer
        expectedHostId="test-host"
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
        showSessionOptions
      />
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "保留的草稿" } });
    const summary = await screen.findByTestId("session-options-summary");
    expect(summary).toHaveTextContent("计划");
    // 当前权限 = 完全信任 → 摘要另带放宽提示
    expect(summary.textContent?.match(/完全信任/g)).toHaveLength(1);
    expect(summary.getAttribute("aria-label")?.match(/完全信任/g)).toHaveLength(1);
    expect(within(summary).getByTestId("session-options-widened")).toHaveTextContent("完全信任");

    const toolbar = screen.getByTestId("composer-toolbar");
    expect(within(toolbar).getByTestId("attach-add")).toBeVisible();
    expect(within(toolbar).getByTestId("session-options-summary")).toBeVisible();
    expect(within(toolbar).getByTestId("composer-send")).toBeVisible();
    // 摘要不是第二个发送入口
    expect(within(toolbar).getAllByTestId("composer-send")).toHaveLength(1);

    fireEvent.click(summary);
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).getByTestId("session-option-select-mode")).toBeVisible();
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    await waitFor(() => expect(screen.queryByTestId("session-options-sheet")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("保留的草稿");
    expect(screen.getByText(/排队中的一条/)).toBeInTheDocument();
  });

  it("只改选项绝不发消息、入队或终止；模式与权限按 group 分开提交", async () => {
    const fetchMock = installComposerFetch({});
    render(
      <MessageComposer
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
        showSessionOptions
      />
    );
    await screen.findByTestId("composer-input");
    await screen.findByTestId("session-options-summary");

    fireEvent.click(screen.getByTestId("session-options-summary"));
    let sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(screen.getByTestId("session-options-status")).toBeVisible());
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));

    fireEvent.click(screen.getByTestId("session-options-summary"));
    sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.filter((call) => String(call[0]).includes("/session-mode/switch"))
      ).toHaveLength(2)
    );

    const switchCalls = fetchMock.mock.calls.filter((call) =>
      String(call[0]).includes("/session-mode/switch")
    );
    expect(JSON.parse(String(switchCalls[0][1]?.body))).toMatchObject({
      sessionId: SID,
      target: "default",
      group: "mode",
    });
    expect(JSON.parse(String(switchCalls[1][1]?.body))).toMatchObject({
      sessionId: SID,
      target: "readOnly",
      group: "permission",
    });

    const mutating = fetchMock.mock.calls.filter((call) => {
      const url = String(call[0]);
      const method = String(call[1]?.method ?? "GET").toUpperCase();
      if (method === "GET") return false;
      return (
        /\/session-send(?:\/guarded)?$/.test(url) ||
        url.includes("/session-queue") ||
        url.includes("/codex/turn/interrupt")
      );
    });
    expect(mutating).toEqual([]);
  });
});

// ==== C08 / R10：组合写入必须用写前端权威重读的基线 =====
describe("C08：会话选项写前重读", () => {
  it.each(["mode", "permission"] as const)(
    "写前重读发现已编辑的 %s 被外部修改时不发送任何 POST",
    async (changed) => {
      let reads = 0;
      const posts: unknown[] = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.includes("/session-mode/switch")) {
            posts.push(init?.body);
            return json({ status: "key_sent", verified: true });
          }
          if (url.includes("/session-mode")) {
            reads += 1;
            return json(
              reads >= 3
                ? codexView(
                    changed === "mode"
                      ? { modeCurrent: "default" }
                      : { permissionCurrent: "acceptEdits" }
                  )
                : codexView()
            );
          }
          throw new Error(`unexpected fetch: ${url}`);
        })
      );
      render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
      fireEvent.click(await screen.findByTestId("session-options-summary"));
      const sheet = await screen.findByTestId("session-options-sheet");
      await waitFor(() => expect(reads).toBe(2));
      await waitFor(() =>
        expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
      );
      fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
        target: { value: "default" },
      });
      fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
        target: { value: "readOnly" },
      });
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      await within(sheet).findByTestId("session-options-status");
      expect(reads).toBeGreaterThanOrEqual(3);
      expect(posts).toHaveLength(0);
    }
  );

  it.each(["目标值", "旧值", "读取失败"] as const)(
    "首步写入后回读%s时才决定是否发送第二步",
    async (result) => {
      let reads = 0;
      const posts: Array<Record<string, unknown>> = [];
      const readback = deferred<Response>();
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.includes("/session-mode/switch")) {
            posts.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
            return json({ status: "key_sent", verified: true });
          }
          if (url.includes("/session-mode")) {
            reads += 1;
            if (reads === 4) return readback.promise;
            return json(
              reads > 4
                ? codexView({ modeCurrent: "default", permissionCurrent: "readOnly" })
                : codexView()
            );
          }
          throw new Error(`unexpected fetch: ${url}`);
        })
      );
      render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
      fireEvent.click(await screen.findByTestId("session-options-summary"));
      const sheet = await screen.findByTestId("session-options-sheet");
      await waitFor(() => expect(reads).toBe(2));
      await waitFor(() =>
        expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
      );
      fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
        target: { value: "default" },
      });
      fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
        target: { value: "readOnly" },
      });
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      try {
        await waitFor(() => expect(reads).toBe(4));
        expect(posts).toHaveLength(1);
        expect(posts[0]).toMatchObject({ sessionId: SID, group: "mode", target: "default" });
      } finally {
        await act(async () => {
          readback.resolve(
            result === "读取失败"
              ? json({ error: "read_failed" }, 503)
              : json(codexView({ modeCurrent: result === "目标值" ? "default" : "plan" }))
          );
        });
      }
      if (result === "目标值") {
        await waitFor(() => expect(posts).toHaveLength(2));
        expect(posts[1]).toMatchObject({ sessionId: SID, group: "permission", target: "readOnly" });
      } else {
        await within(sheet).findByTestId("session-options-status");
        expect(posts).toHaveLength(1);
      }
    }
  );

  it("首步生效但步间读取失败后重新核对，只提交剩余字段", async () => {
    let reads = 0;
    const posts: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          reads += 1;
          if (reads === 4) return json({ error: "read_failed" }, 503);
          return json(
            reads >= 5
              ? codexView({
                  modeCurrent: "default",
                  permissionCurrent: posts.length >= 2 ? "readOnly" : "default",
                })
              : codexView()
          );
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    await waitFor(() => expect(reads).toBe(2));
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
    const mode = within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement;
    const permission = within(sheet).getByTestId(
      "session-option-select-permission"
    ) as HTMLSelectElement;
    fireEvent.change(mode, { target: { value: "default" } });
    fireEvent.change(permission, { target: { value: "readOnly" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-recheck");
    expect(posts).toHaveLength(1);
    expect(posts[0]).toMatchObject({ sessionId: SID, group: "mode", target: "default" });

    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(5));
    await waitFor(() => expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull());
    expect(mode.value).toBe("default");
    expect(permission.value).toBe("readOnly");
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1]).toMatchObject({ sessionId: SID, group: "permission", target: "readOnly" });
  });

  it("步间读取发现剩余字段被外部修改时保留草稿并停止第二 POST", async () => {
    let reads = 0;
    const posts: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          reads += 1;
          return json(
            reads >= 4
              ? codexView({
                  modeCurrent: "default",
                  permissionCurrent: posts.length >= 2 ? "readOnly" : "acceptEdits",
                })
              : codexView()
          );
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    await waitFor(() => expect(reads).toBe(2));
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-status");
    expect(reads).toBeGreaterThanOrEqual(4);
    expect(posts).toHaveLength(1);
    expect(posts[0]).toMatchObject({ sessionId: SID, group: "mode", target: "default" });
    expect(
      (within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement).value
    ).toBe("default");
    expect(
      (within(sheet).getByTestId("session-option-select-permission") as HTMLSelectElement).value
    ).toBe("readOnly");
  });

  it("C08 首步 POST 网络错误但实际生效，重核后只提交剩余字段", async () => {
    let reads = 0;
    let hostMode: "plan" | "default" = "plan";
    let hostPermission: "default" | "readOnly" = "default";
    const posts: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
          posts.push(body);
          if (posts.length === 1) {
            hostMode = "default";
            throw new TypeError("response lost");
          }
          if (body.group === "mode") hostMode = body.target as typeof hostMode;
          if (body.group === "permission") hostPermission = body.target as typeof hostPermission;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          reads += 1;
          return json(codexView({ modeCurrent: hostMode, permissionCurrent: hostPermission }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    await waitFor(() => expect(reads).toBe(2));
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
    const mode = within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement;
    const permission = within(sheet).getByTestId(
      "session-option-select-permission"
    ) as HTMLSelectElement;
    fireEvent.change(mode, { target: { value: "default" } });
    fireEvent.change(permission, { target: { value: "readOnly" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    fireEvent.click(await within(sheet).findByTestId("session-options-recheck"));
    await waitFor(() => expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull());
    const modeAfterRecheck = mode.value;
    const permissionAfterRecheck = permission.value;
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts.length).toBeGreaterThanOrEqual(2));
    expect(posts).toEqual([
      expect.objectContaining({ sessionId: SID, group: "mode", target: "default" }),
      expect.objectContaining({ sessionId: SID, group: "permission", target: "readOnly" }),
    ]);
    expect(modeAfterRecheck).toBe("default");
    expect(permissionAfterRecheck).toBe("readOnly");
  });

  it("C08 步间剩余字段漂移：已确认字段不阻塞，第二次 Apply 只提交剩余字段", async () => {
    let reads = 0;
    const posts: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          reads += 1;
          return json(
            reads >= 4
              ? codexView({
                  modeCurrent: "default",
                  permissionCurrent: posts.length >= 2 ? "readOnly" : "acceptEdits",
                })
              : codexView()
          );
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    await waitFor(() => expect(reads).toBe(2));
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-status");
    expect(posts).toEqual([
      expect.objectContaining({ sessionId: SID, group: "mode", target: "default" }),
    ]);
    expect(
      (within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement).value
    ).toBe("default");
    expect(
      (within(sheet).getByTestId("session-option-select-permission") as HTMLSelectElement).value
    ).toBe("readOnly");
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await flush();
    // mode 已由步间回读独立确认；permission 从未发出（明确零写），不进入未决。
    // 第二次 Apply 以新鲜基线重读后只提交剩余字段（不是重发可能已写项）。
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1]).toMatchObject({ sessionId: SID, group: "permission", target: "readOnly" });
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
  });

  it.each(["写前 GET", "首个 POST"] as const)(
    "%s 失败时同次应用的后续字段不得发出 POST",
    async (failure) => {
      let reads = 0;
      const posts: Array<Record<string, unknown>> = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.includes("/session-mode/switch")) {
            posts.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
            if (failure === "首个 POST" && posts.length === 1) {
              return json({ error: "blocked_by_dialog", reason: "终端有待决对话框" }, 409);
            }
            return json({ status: "key_sent", verified: true });
          }
          if (url.includes("/session-mode")) {
            reads += 1;
            if (failure === "写前 GET" && reads === 3) {
              return json({ error: "read_failed" }, 503);
            }
            return json(codexView());
          }
          throw new Error(`unexpected fetch: ${url}`);
        })
      );

      render(
        <TerminalSessionOptions
          session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
        />
      );
      fireEvent.click(await screen.findByTestId("session-options-summary"));
      const sheet = await screen.findByTestId("session-options-sheet");
      await waitFor(() => expect(reads).toBe(2));
      await waitFor(() =>
        expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
      );
      fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
        target: { value: "default" },
      });
      fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
        target: { value: "readOnly" },
      });
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      await within(sheet).findByTestId("session-options-status");

      expect(reads).toBeGreaterThanOrEqual(3);
      if (failure === "写前 GET") {
        expect(posts).toHaveLength(0);
      } else {
        expect(posts).toHaveLength(1);
        expect(posts[0]).toMatchObject({ sessionId: SID, group: "mode", target: "default" });
      }
    }
  );

  it("面板打开后宿主被别处改动：只改强度时不得把旧模型一起写回去", async () => {
    let modeGets = 0;
    const switchBodies: Array<Record<string, unknown>> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) {
        switchBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
        return json({ status: "key_sent", verified: true, hint: "已切换" });
      }
      if (url.includes("/session-mode")) {
        modeGets += 1;
        // 首次读到 plan；之后宿主已被别处改成 default（用户没在这个面板里改模式）。
        return json(codexView({ modeCurrent: modeGets === 1 ? "plan" : "default" }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
      />
    );
    expect(await screen.findByTestId("session-options-summary")).toHaveTextContent("计划");

    // 只改权限（不碰模式）。
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const select = within(sheet).getByTestId(
      "session-option-select-permission"
    ) as HTMLSelectElement;
    fireEvent.change(select, { target: { value: "readOnly" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    await waitFor(() => expect(switchBodies.length).toBeGreaterThan(0));
    // 关键：写出去的请求里不得出现「旧模式 plan」——那会把宿主的 default 覆盖回去。
    for (const body of switchBodies) {
      expect(JSON.stringify(body)).not.toContain('"mode"');
    }
  });
});

// ==== terminal_input_required：需人工终端输入的档位（不可单键直达）====
// 后端对只能靠输入文本实现的档位返回 selectable:false + reason=terminal_input_required。
// 契约：
// - 该档不得伪装成可选目标；其所在轴没有足够的单键直达档时整组如实降级并显示
//   现有 mobile.question.terminalInputRequired 人工终端提示（中英文同一键）；
// - 同屏另一条安全单键档位（step = 一次 shift+tab）不受影响，仍可提交。
describe("SessionOptions：terminal_input_required 档位提示", () => {
  /** 模式轴：plan 单键直达；default 需人工终端输入（不可选）。权限轴：安全单键 step。 */
  function terminalOnlyView(): SessionModeView {
    return {
      tool: "codex",
      current: "plan",
      currentLabel: "计划",
      readback: true,
      switchKind: "slashCommand",
      structure: "twoAxis",
      groups: [
        {
          id: "mode",
          label: "模式",
          step: false,
          readback: true,
          layout: "tiers",
          current: "plan",
          currentLabel: "计划",
          currentSource: "screen",
          tiers: [
            { mode: "plan", label: "计划", selectable: true },
            {
              mode: "default",
              label: "操作",
              selectable: false,
              reason: "terminal_input_required",
            },
          ],
          legacy: [],
        },
        {
          id: "permission",
          label: "权限",
          step: true,
          readback: true,
          current: "default",
          currentLabel: "默认",
          currentSource: "screen",
          tiers: [
            { mode: "default", label: "默认", selectable: true },
            { mode: "acceptEdits", label: "自动审批", selectable: true },
          ],
          legacy: [],
        },
      ],
    };
  }

  it("Kimi 仅能在终端操作时说明限制，不显示发送失败回执", () => {
    const view = { ...terminalOnlyView(), tool: "kimi" };
    const mode = projectTerminalModeOptions(view).find((option) => option.key === "mode");
    expect(mode?.availability).toBe("readOnly");
    expect(mode?.reason).toContain("请在 Kimi 中修改");
  });

  it("投影：terminal_input_required 档不进入可选目标，整组降级为只读并带人工终端提示", () => {
    const options = projectTerminalModeOptions(terminalOnlyView());
    const mode = options.find((item) => item.key === "mode")!;
    // 只读且可选目标不足两个 → choices 为空（与既有的单档只读同口径），
    // 不得把唯一可选档伪装成切换目标。
    expect(mode.availability).toBe("readOnly");
    expect(mode.choices).toEqual([]);
    // 当前档仍如实回显，现有 i18n 人工终端提示作为只读原因可见。
    expect(mode.current).toBe("计划");
    expect(mode.reason).toBe("请到终端手动输入，当前操作未发送。");
    // 同屏安全单键轴仍可编辑（step 不依赖目标档，不被另一轴的阻断传染）。
    const permission = options.find((item) => item.key === "permission")!;
    expect(permission.availability).toBe("editable");
    expect(permission.control).toBe("step");
    expect(permission.current).toBe("默认");
  });

  it("中文页面：Sheet 显示现有 terminalInputRequired 提示，同屏安全单键档位仍可提交", async () => {
    const switchBodies: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) return json(terminalOnlyView());
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(
      <TerminalSessionOptions
        session={{ id: SID, agentType: "codex", pid: 4242, title: "修复登录" }}
      />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");

    // 阻断档不渲染成目标档下拉；整组以只读呈现，并显示现有 i18n 人工终端提示。
    expect(within(sheet).queryByTestId("session-option-select-mode")).toBeNull();
    expect(within(sheet).getByTestId("session-option-readonly-mode")).toHaveTextContent(
      "请到终端手动输入，当前操作未发送。"
    );

    // 同屏安全单键档位（step）不被阻断：按钮在场且一次点击恰好发一次写请求。
    const step = within(sheet).getByTestId("session-option-step-permission");
    expect(step).toHaveTextContent("切换模式");
    // 打开 Sheet 触发的权威重读在途时表单整体禁用；等它落地再操作。
    await waitFor(() => expect(step).not.toBeDisabled());
    fireEvent.click(step);
    await waitFor(() => expect(switchBodies).toHaveLength(1));
    expect(switchBodies[0]).toMatchObject({
      sessionId: SID,
      group: "permission",
      target: "default",
    });
  });

  it("英文页面：同一载荷显示现有英文 terminalInputRequired 提示，安全单键档位仍可用", async () => {
    await i18n.changeLanguage("en");
    try {
      render(
        <SessionOptionsSlot
          sessionId={SID}
          toolLabel="Codex"
          sessionLabel="fix login"
          options={projectTerminalModeOptions(terminalOnlyView())}
          onApply={vi.fn(async () => [])}
        />
      );
      fireEvent.click(screen.getByTestId("session-options-summary"));
      const sheet = await screen.findByTestId("session-options-sheet");

      expect(within(sheet).getByTestId("session-option-readonly-mode")).toHaveTextContent(
        "Please enter this manually in the terminal. Nothing was sent."
      );
      const step = within(sheet).getByTestId("session-option-step-permission");
      expect(step).toHaveTextContent("Switch mode");
      expect(step).not.toBeDisabled();

      // 安全档位仍可操作：没有目标档下拉被误降级成选择器。
      expect(within(sheet).queryByTestId("session-option-select-mode")).toBeNull();
    } finally {
      await i18n.changeLanguage("zh");
    }
  });
});

// ==== failed 回执的投递确定度（实际 SessionOptions 入口）====
// 终端写入口返回 200 {status:"failed", error:"…"} 时，failed 不等于零写：
// - INJECT_FOCUS_DRIFT_UNCERTAIN = 按键可能已送达 → 必须按「结果未知」呈现、
//   登记现有待核对锁；未核对前再次 Apply 不得再发任何写请求；
// - 明确未发送错误（INJECT_SEND_NOT_STARTED）→ 不登记锁、可立即重试，也不得
//   显示成「结果未知」。
describe("SessionOptions：failed 回执的投递确定度", () => {
  const targetKey = sessionOptionTargetKey({ agentType: "codex", pid: 4242 });

  function stubSwitchFailure(error: string) {
    const posts: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          return json({ status: "failed", error });
        }
        if (url.includes("/session-mode")) return json(codexView());
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    return posts;
  }

  async function openSheetAndApplyMode() {
    render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    // 打开 Sheet 触发的权威重读在途时表单禁用；等它落地再操作。
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    return sheet;
  }

  it("INJECT_FOCUS_DRIFT_UNCERTAIN（可能已送达）→ 登记待核对锁，未核对前不得再次发送", async () => {
    const posts = stubSwitchFailure("INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达，请先核对终端");
    const sheet = await openSheetAndApplyMode();

    const status = await within(sheet).findByTestId("session-options-status");
    // 可能已送达 ≠ 修改失败：按结果未知呈现，并给出重新核对入口。
    expect(status).toHaveTextContent("结果未知");
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(true)
    );
    expect(within(sheet).getByTestId("session-options-recheck")).toBeTruthy();
    expect(posts).toHaveLength(1);

    // 未核对前再次 Apply：锁只回执「未提交」，不得再发写请求。
    const mode = within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement;
    if (mode.value !== "default") {
      fireEvent.change(mode, { target: { value: "default" } });
    }
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("未提交")
    );
    expect(posts).toHaveLength(1);
  });

  it("INJECT_SEND_NOT_STARTED（明确未发送）→ 不登记待核对锁，可立即重试", async () => {
    const posts = stubSwitchFailure("INJECT_SEND_NOT_STARTED: 终端按键进程未启动，本次未发送");
    const sheet = await openSheetAndApplyMode();

    const status = await within(sheet).findByTestId("session-options-status");
    expect(status).toHaveTextContent("终端按键进程未启动，本次未发送");
    // 不得把明确未发送错误标成「结果未知/可能已送达」。
    expect(status).not.toHaveTextContent("结果未知");
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(false);
    expect(posts).toHaveLength(1);

    // 明确未发送 = 允许立即重试：重新选择并应用，第二次 POST 照常发出。
    const mode = within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement;
    if (mode.value !== "default") {
      fireEvent.change(mode, { target: { value: "default" } });
    }
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toHaveLength(2));
  });
});

// ==== 独立审查回归：相对动作的核对解锁 / 明确零投递不锁死 ====
describe("SessionOptions：相对 step 的屏读核对与明确零投递", () => {
  const opencodeTargetKey = sessionOptionTargetKey({ agentType: "opencode", pid: 4242 });

  /** OpenCode 单轴视图，current 由屏读现场决定。 */
  function opencodeAt(current: "default" | "plan"): SessionModeView {
    const view = opencodeSingleAxis();
    const label = current === "plan" ? "计划" : "默认";
    view.current = current;
    view.currentLabel = label;
    view.groups![0].current = current;
    view.groups![0].currentLabel = label;
    view.groups![0].currentSource = "screen";
    return view;
  }

  it("可能已送达的 step：屏读看到实际档已改变时，重新核对可解锁", async () => {
    let screenMode: "default" | "plan" = "default";
    const switchBodies: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          // 可能已送达：step 的落点不是前端能预测的目标档。
          return json({ status: "failed", error: "INJECT_FOCUS_DRIFT_UNCERTAIN: 按键可能已送达" });
        }
        if (url.includes("/session-mode")) return json(opencodeAt(screenMode));
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "opencode", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const step = within(sheet).getByTestId("session-option-step-mode");
    await waitFor(() => expect(step).not.toBeDisabled());
    fireEvent.click(step);
    await waitFor(() => expect(switchBodies).toHaveLength(1));
    await waitFor(() =>
      expect(
        sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, opencodeTargetKey)
      ).toBe(true)
    );
    expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("结果未知");

    // 相对动作的实际落点由屏读决定（"下一档"不是可预测的 default 字面目标）：
    // 屏读显示已经切到另一档 = 本次 step 已发生，核对应把锁解开。
    screenMode = "plan";
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(
        sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, opencodeTargetKey)
      ).toBe(false)
    );
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划");
    expect(switchBodies).toHaveLength(1);
  });

  it("明确 409 screen_unavailable 是零投递：显示未提交、不登记待核对锁，可立即重试", async () => {
    const targetKey = sessionOptionTargetKey({ agentType: "codex", pid: 4242 });
    let switchCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          switchCalls += 1;
          // 屏读不可用发生在注入之前：后端明确拒绝，本次零投递。
          return json({ error: "screen_unavailable" }, 409);
        }
        if (url.includes("/session-mode")) return json(codexView());
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const select = within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement;
    await waitFor(() => expect(select).not.toBeDisabled());
    fireEvent.change(select, { target: { value: "default" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    const status = await within(sheet).findByTestId("session-options-status");
    expect(status).toHaveTextContent("未提交");
    expect(status).not.toHaveTextContent("结果未知");
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(false);
    expect(switchCalls).toBe(1);

    // 不锁死：明确零投递允许立即重试，同一草案再次 Apply 照常发一次 POST。
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(switchCalls).toBe(2));
  });
});

// ==== Task 13 复审缺口：真实会话页入口（TerminalSessionOptions）的缺证/不支持恢复 ====
// SessionDetail 实际挂载 TerminalSessionOptions，不是 ModeBar。旧实现收到 unsupported
// 时投影为空 → Sheet 整体隐藏；暂时缺证时 Sheet 里也没有专用提示/重读。下面从真实
// 入口验证两类提示、手动 GET、C08 目标/代际/读票/锁校验与恢复写入。
describe("TerminalSessionOptions：模式降级提示与手动重读（Task 13 复审）", () => {
  const SID_T13 = "session_000000000000000000000000000000c";
  const unsupportedView = (): SessionModeView => ({
    tool: "workbuddy",
    current: null,
    currentLabel: null,
    readback: false,
    switchKind: "unsupported",
    structure: "none",
    groups: [],
  });
  const missingEvidenceView = (): SessionModeView => ({
    ...codexView(),
    current: null,
    currentLabel: null,
    groups: codexView().groups?.map((group) => ({
      ...group,
      current: null,
      currentLabel: null,
      currentSource: "null" as const,
    })),
  });

  it("unsupported：摘要 + Sheet 内「宿主不支持」提示与重读入口，重读拿到可用结构后恢复写入", async () => {
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts += 1;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          gets += 1;
          // 挂载首读 + 打开 Sheet 自动重读都 unsupported；只有显式重读恢复。
          return json(gets <= 2 ? unsupportedView() : codexView());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ id: SID_T13, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).getByTestId("session-options-mode-degraded-hint")).toHaveTextContent(
      "宿主不支持"
    );
    const recheck = within(sheet).getByTestId("session-options-recheck");
    fireEvent.click(recheck);
    // 重读命中 → 降级入口让位给正常选项槽（Sheet 由新槽自己打开）
    await waitFor(() => expect(screen.queryByTestId("session-options-mode-recheck")).toBeNull());
    expect(screen.queryByTestId("session-options-mode-degraded-hint")).toBeNull();
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const normalSheet = await screen.findByTestId("session-options-sheet");
    const select = await within(normalSheet).findByTestId("session-option-select-mode");
    fireEvent.change(select, { target: { value: "default" } });
    fireEvent.click(within(normalSheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(1));
    expect(gets).toBeGreaterThanOrEqual(2);
  });

  it("暂时缺证：Sheet 内「暂时读不到终端屏读证据」提示 + 重读；有待核对锁时重读成功后解锁并可写", async () => {
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts += 1;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          gets += 1;
          // 挂载首读 + 打开 Sheet 的自动重读都缺证；只有显式重读（第 3 次）才恢复。
          return json(gets <= 2 ? missingEvidenceView() : codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        sessionOptionTargetKey({ agentType: "codex", pid: 4242 })
      )
    );

    render(<TerminalSessionOptions session={{ id: SID_T13, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const hint = await within(sheet).findByTestId("session-options-mode-degraded-hint");
    expect(hint).toHaveTextContent("暂时读不到终端屏读证据");
    expect(
      sessionOptionNeedsRecheck(
        SID_T13,
        TERMINAL_MODE_OPERATION_CHANNEL,
        sessionOptionTargetKey({ agentType: "codex", pid: 4242 })
      )
    ).toBe(true);
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(
        sessionOptionNeedsRecheck(
          SID_T13,
          TERMINAL_MODE_OPERATION_CHANNEL,
          sessionOptionTargetKey({ agentType: "codex", pid: 4242 })
        )
      ).toBe(false)
    );
    await waitFor(() => expect(screen.queryByTestId("session-options-mode-recheck")).toBeNull());
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const normalSheet = await screen.findByTestId("session-options-sheet");
    const select = await within(normalSheet).findByTestId("session-option-select-mode");
    fireEvent.change(select, { target: { value: "plan" } });
    fireEvent.click(within(normalSheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(1));
  });

  it("重读失败/旧值漂移：保留待核对锁与重读入口，不解锁也不放行写入", async () => {
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) throw new Error("unexpected switch");
        if (url.includes("/session-mode")) {
          gets += 1;
          // 首读缺证；重读仍缺证（模拟失败/漂移，权威值没落地）
          return json(missingEvidenceView());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    const targetKey = sessionOptionTargetKey({ agentType: "codex", pid: 4242 });
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        targetKey
      )
    );

    render(<TerminalSessionOptions session={{ id: SID_T13, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const recheck = await within(sheet).findByTestId("session-options-recheck");
    fireEvent.click(recheck);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    expect(sessionOptionNeedsRecheck(SID_T13, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(
      true
    );
    expect(within(sheet).getByTestId("session-options-mode-recheck")).toBeTruthy();
  });
});

// ==== T13 scoped 复审：冻结身份 / 单一重读入口 / Sheet 键盘壳 ====
describe("TerminalSessionOptions：核对冻结身份与降级 Sheet 契约（T13 复审轮 2）", () => {
  const SID_T13B = "session_000000000000000000000000000000d";
  const keyFor = (pid?: number) => sessionOptionTargetKey({ agentType: "codex", pid });
  function missingView(): SessionModeView {
    const base = codexView();
    return {
      ...base,
      current: null,
      currentLabel: null,
      groups: base.groups?.map((g) => ({
        ...g,
        current: null,
        currentLabel: null,
        currentSource: "null" as const,
      })),
    };
  }

  it("同 SID 换 PID：重读 GET 在途时目标实例漂移 → 迟到响应不落视图、不解锁、零 POST", async () => {
    let gets = 0;
    let posts = 0;
    const pendingGet = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts += 1;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          gets += 1;
          // 挂载首读 + 打开 Sheet 自动重读都缺证；显式重读（第 3 次）detain。
          if (gets <= 2) return json(missingView());
          return pendingGet.promise;
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    const oldKey = keyFor(111);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13B,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        oldKey
      )
    );
    const { rerender } = render(
      <TerminalSessionOptions session={{ id: SID_T13B, agentType: "codex", pid: 111 }} />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBe(3));

    // 冻结身份的核对 GET 在途，同 SID 换实例（PID 111 → 222）→ 不再成立
    rerender(<TerminalSessionOptions session={{ id: SID_T13B, agentType: "codex", pid: 222 }} />);
    await act(async () => {
      pendingGet.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));

    // 旧实例的锁不被新实例的迟到响应清掉；不得凭迟到响应写入。
    expect(sessionOptionNeedsRecheck(SID_T13B, TERMINAL_MODE_OPERATION_CHANNEL, oldKey)).toBe(true);
    expect(posts).toBe(0);
    expect(screen.queryByTestId("session-option-select-mode")).toBeNull();
  });

  it("缺证 + 已有 outcome：Sheet 只有一处重读入口，成功统一清 outcomes 与提示，失败保留锁", async () => {
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode")) {
          gets += 1;
          return json(gets <= 2 ? missingView() : codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${String(input)}`);
      })
    );
    const targetKey = keyFor(4242);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13B,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        targetKey
      )
    );
    render(<TerminalSessionOptions session={{ id: SID_T13B, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    // 既有 outcome 的「结果未知」重读钮 + 模式缺证重读钮必须收敛为一处。
    await within(sheet).findByText("结果未知：已保留当前已知值，请到终端核对");
    // 单一入口：通用 recheck 钮只有一个，mode-recheck 只是它的兼容包装。
    expect(within(sheet).getAllByTestId("session-options-recheck")).toHaveLength(1);
    expect(within(sheet).getAllByTestId("session-options-mode-recheck")).toHaveLength(1);
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID_T13B, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(
        false
      )
    );
    await waitFor(() => expect(screen.queryByText(/结果未知/)).toBeNull());
  });

  it("空投影降级 Sheet 复用正常壳：aria 名称、打开聚焦、Escape 关闭、关闭回焦、Tab 约束", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode")) {
          return json({
            tool: "workbuddy",
            current: null,
            currentLabel: null,
            readback: false,
            switchKind: "unsupported",
            structure: "none",
            groups: [],
          });
        }
        throw new Error(`unexpected fetch: ${String(input)}`);
      })
    );
    render(
      <TerminalSessionOptions session={{ id: SID_T13B, agentType: "workbuddy", pid: 4242 }} />
    );
    const summary = await screen.findByTestId("session-options-summary");
    expect(summary.getAttribute("aria-label")).toBeTruthy();
    fireEvent.click(summary);
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(sheet.getAttribute("aria-labelledby")).toBeTruthy();
    expect(document.activeElement === sheet || sheet.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("session-options-sheet")).toBeNull());
    expect(document.activeElement).toBe(summary);
  });

  it("从 MessageComposer 真实挂载链路：按钮可用才点击，禁用期点按钮/包装零额外 GET，deferred 500 后保锁", async () => {
    let modeGets = 0;
    const failedGet = deferred<Response>();
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/m/api/v1/channel"))
        return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
      if (url.includes("/session-send-info"))
        return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
      if (url.includes("/session-approve-options"))
        return json({
          available: false,
          options: [],
          verifiedWith: "t",
          currentVersion: null,
          drift: false,
        });
      if (url.includes("/session-question")) return json({ available: false, questions: [] });
      if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
      if (url.includes("/session-mode")) {
        modeGets += 1;
        // 挂载首读 + 打开 Sheet 自动重读都缺证；显式重读（第 3 次）挂 deferred 500。
        if (modeGets <= 2) return json(missingView());
        return failedGet.promise;
      }
      if (url.includes("/session-send")) return json({ status: "delivered" });
      if (url.includes("/session-queue")) return json({ items: [] });
      throw new Error(`unexpected fetch: ${url} ${init?.method ?? "GET"}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const targetKey = keyFor(4242);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13B,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        targetKey
      )
    );
    render(
      <MessageComposer
        session={{ id: SID_T13B, agentType: "codex", pid: 4242, title: "真实挂载" }}
        showSessionOptions
      />
    );
    const summary = await screen.findByTestId("session-options-summary");
    fireEvent.click(summary);
    const sheet = await screen.findByTestId("session-options-sheet");
    const button = (await within(sheet).findByTestId(
      "session-options-recheck"
    )) as HTMLButtonElement;
    const wrapper = within(sheet).getByTestId("session-options-mode-recheck");
    expect(button.disabled).toBe(false); // 点击前按钮确实可用
    // 复审轮 5：按钮可用时直接点父包装也零 GET（handler 只在按钮本体）。
    fireEvent.click(wrapper);
    expect(modeGets).toBe(2);
    fireEvent.click(button);
    await waitFor(() => expect(modeGets).toBe(3)); // 明确等到手动 GET 发出
    expect(button.disabled).toBe(true);
    // 禁用期间点按钮本体与外层包装都不得再发 GET（包装不再是 handler 宿主）。
    fireEvent.click(button);
    fireEvent.click(wrapper);
    expect(modeGets).toBe(3);
    await act(async () => {
      failedGet.resolve(new Response("gateway error", { status: 500 }));
    });
    await waitFor(() => expect(button.disabled).toBe(false)); // 等失败处理完成
    expect(sessionOptionNeedsRecheck(SID_T13B, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(
      true
    );
    expect(within(sheet).getByTestId("session-options-mode-degraded-hint")).toBeTruthy();
    expect(
      fetchMock.mock.calls.filter((c) => String(c[0]).includes("/session-mode/switch"))
    ).toHaveLength(0);
  });
});

// ==== T13 scoped 复审轮 3：所有 GET 冻结身份 / 按钮点击 / 真实 Tab 焦点 ====
describe("TerminalSessionOptions：开窗 GET 身份冻结与 Sheet 键盘契约（T13 复审轮 3）", () => {
  const SID_T13C = "session_000000000000000000000000000000e";
  const keyFor = (pid?: number) => sessionOptionTargetKey({ agentType: "codex", pid });
  function missingView(): SessionModeView {
    const base = codexView();
    return {
      ...base,
      current: null,
      currentLabel: null,
      groups: base.groups?.map((g) => ({
        ...g,
        current: null,
        currentLabel: null,
        currentSource: "null" as const,
      })),
    };
  }

  it("开窗自动 GET 延迟返回时换 PID：旧响应不得落到新实例视图，也不得解锁", async () => {
    let gets = 0;
    const openGet = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
        if (url.includes("/session-mode")) {
          gets += 1;
          if (gets === 1) return json(missingView());
          if (gets === 2) return openGet.promise; // 开窗自动 GET，held
          return json(codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    const oldKey = keyFor(111);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13C,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        oldKey
      )
    );
    const { rerender } = render(
      <TerminalSessionOptions session={{ id: SID_T13C, agentType: "codex", pid: 111 }} />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    await waitFor(() => expect(gets).toBe(2));

    // 开窗 GET 在途，同 SID 换实例 111 → 222
    rerender(<TerminalSessionOptions session={{ id: SID_T13C, agentType: "codex", pid: 222 }} />);
    await act(async () => {
      openGet.resolve(json(codexView({ modeCurrent: "default" })));
      await Promise.resolve();
    });

    // 旧响应迟到不得落视图（新实例的字段不该出现旧 GET 内容），旧锁保守保留。
    expect(screen.queryByTestId("session-option-select-mode")).toBeNull();
    expect(sessionOptionNeedsRecheck(SID_T13C, TERMINAL_MODE_OPERATION_CHANNEL, oldKey)).toBe(true);
  });

  it("按钮本体点击（非外层 span）：deferred HTTP 500 完成后锁/提示保留、零 POST、按钮恢复可用", async () => {
    let gets = 0;
    const failedGet = deferred<Response>();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
      if (url.includes("/session-mode")) {
        gets += 1;
        if (gets <= 2) return json(missingView());
        return failedGet.promise;
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const targetKey = keyFor(4242);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13C,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        targetKey
      )
    );
    render(<TerminalSessionOptions session={{ id: SID_T13C, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const button = within(sheet).getByTestId("session-options-recheck") as HTMLButtonElement;
    fireEvent.click(button);
    expect(button.disabled).toBe(true); // 请求在途
    await act(async () => {
      failedGet.resolve(new Response("gateway error", { status: 500 }));
    });
    await waitFor(() => expect(button.disabled).toBe(false)); // 失败处理完成
    expect(sessionOptionNeedsRecheck(SID_T13C, TERMINAL_MODE_OPERATION_CHANNEL, targetKey)).toBe(
      true
    );
    expect(within(sheet).getByTestId("session-options-mode-degraded-hint")).toBeTruthy();
    expect(
      fetchMock.mock.calls.filter((c) => String(c[0]).includes("/session-mode/switch"))
    ).toHaveLength(0);
  });

  it("Tab 在 Sheet 内首尾循环；成功重读移除当前按钮后焦点仍在 Sheet 内", async () => {
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode")) {
          gets += 1;
          return json(gets <= 2 ? missingView() : codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID_T13C, agentType: "codex", pid: 4242 }} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const focusables = Array.from(
      sheet.querySelectorAll<HTMLElement>("button:not(:disabled), select")
    );
    expect(focusables.length).toBeGreaterThan(1);
    focusables[0].focus();
    fireEvent.keyDown(document, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(focusables[focusables.length - 1]);
    fireEvent.keyDown(document, { key: "Tab" });
    expect(document.activeElement).toBe(focusables[0]);

    const button = within(sheet).getByTestId("session-options-recheck") as HTMLButtonElement;
    button.focus();
    fireEvent.click(button);
    await waitFor(() => expect(screen.queryByTestId("session-options-recheck")).toBeNull());
    expect(sheet.contains(document.activeElement)).toBe(true);
  });
});

// ==== T13 复审轮 4：切实例主动失效 / 过期回调只丢自身结果 / 焦点边界 ====
describe("TerminalSessionOptions：身份切换主动失效与过期回调隔离（T13 复审轮 4）", () => {
  const SID_T13D = "session_000000000000000000000000000000f";
  const keyFor = (pid?: number) => sessionOptionTargetKey({ agentType: "codex", pid });
  function missingView(): SessionModeView {
    const base = codexView();
    return {
      ...base,
      current: null,
      currentLabel: null,
      groups: base.groups?.map((g) => ({
        ...g,
        current: null,
        currentLabel: null,
        currentSource: "null" as const,
      })),
    };
  }
  /** 带 pid 的 GET URL（用于按目标区分 A/B 的读）。 */
  function getPid(url: string): string | null {
    return new URL(url, "http://localhost").searchParams.get("expected_pid");
  }

  it("A 开窗 GET 挂起切到 B：B 先返回时 A 的迟到响应不得清 B 的视图或作废 B 的读序", async () => {
    const aGet = deferred<Response>();
    let gets = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
      if (url.includes("/session-mode")) {
        gets += 1;
        // #1 挂载；#2 A 开窗；#3 切实例后 B 主动补读；A 迟到。
        if (gets === 1) return json(missingView());
        if (gets === 2) return aGet.promise;
        return json(codexView({ modeCurrent: "default" }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const oldKey = keyFor(111);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13D,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        oldKey
      )
    );
    const { rerender } = render(
      <TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 111 }} />
    );
    await screen.findByTestId("session-options-summary");
    fireEvent.click(screen.getByTestId("session-options-summary"));
    await waitFor(() => expect(gets).toBe(2)); // A 开窗 GET 在途

    // 切实例：身份变化必须主动失效旧视图并按新目标重读，不依赖 A 的迟到响应。
    rerender(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 222 }} />);
    await waitFor(() => expect(gets).toBe(3));
    await waitFor(() => expect(getPid(String(fetchMock.mock.calls[2][0]))).toBe("222"));
    // B 的新读先落地（摘要展示 B 的值）。
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );

    // A 的旧响应迟到：只丢弃自身结果，不碰 B 的视图/读序，也不解锁 A 的旧锁。
    await act(async () => {
      aGet.resolve(json(missingView()));
    });
    await flush();
    expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作");
    expect(sessionOptionNeedsRecheck(SID_T13D, TERMINAL_MODE_OPERATION_CHANNEL, oldKey)).toBe(true);
    expect(
      fetchMock.mock.calls.filter((c) => String(c[0]).includes("/session-mode/switch"))
    ).toHaveLength(0);
  });

  it("A 开窗 GET 挂起切到 B：A 先成功返回、B 后返回时 B 的有效结果不被作废", async () => {
    const aGet = deferred<Response>();
    const bGet = deferred<Response>();
    let gets = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
      if (url.includes("/session-mode")) {
        gets += 1;
        if (gets === 1) return json(codexView({ modeCurrent: "plan" }));
        if (gets === 2) return aGet.promise; // A 开窗，在途
        if (gets === 3) return bGet.promise; // B 主动补读，在途
        return json(codexView({ modeCurrent: "default" }));
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const { rerender } = render(
      <TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 111 }} />
    );
    await screen.findByTestId("session-options-summary");
    fireEvent.click(screen.getByTestId("session-options-summary"));
    await waitFor(() => expect(gets).toBe(2));

    await act(async () => {
      rerender(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 222 }} />);
    });
    await waitFor(() => expect(gets).toBe(3));
    // A 先返回（成功但身份已漂移）：只丢弃自身，不递增读序、不作废 B 的在途读。
    await act(async () => {
      aGet.resolve(json(codexView({ modeCurrent: "plan" })));
    });
    await flush();
    // B 后返回：必须在 A 已成功落地后仍能写入视图（旧回调没有作废 B 的读票）。
    await act(async () => {
      bGet.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    fireEvent.click(screen.getByTestId("session-options-summary"));
    expect(
      within(await screen.findByTestId("session-options-sheet")).getByTestId(
        "session-option-select-mode"
      )
    ).toBeTruthy();
  });

  it("仅有 outcome 的重读按钮消失后焦点仍在 Sheet 内", async () => {
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode")) {
          gets += 1;
          return json(gets <= 2 ? missingView() : codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${String(input)}`);
      })
    );
    const targetKey = keyFor(4242);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13D,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        targetKey
      )
    );
    // 用 outcome（结果未知）态触发重读：先 Apply 得到 unknown 结论，
    // 重读成功后 degradedKind/字段数都不变，只有 outcome 重读按钮消失。
    const recheck = vi.fn(async () => true);
    render(
      <SessionOptionsSlot
        sessionId={SID_T13D}
        options={[
          option({
            key: "mode",
            current: "plan",
            choices: [
              { value: "plan", label: "计划" },
              { value: "default", label: "操作" },
            ],
          }),
        ]}
        onApply={async () => [{ key: "mode", state: "unknown" }]}
        onRecheck={recheck}
      />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-status");
    const button = within(sheet).getByTestId("session-options-recheck") as HTMLButtonElement;
    // 点击按钮前先确认它确实拿到了焦点（成功移除后焦点会从 body 掉出）。
    button.focus();
    expect(document.activeElement).toBe(button);
    fireEvent.click(button);
    await waitFor(() => expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull());
    expect(sheet.contains(document.activeElement)).toBe(true);
  });

  it("宿主身份晚到只发一次新目标 GET：第一次成功不被第二次失败/挂起作废", async () => {
    resetConfirmedHostIdForTests();
    let gets = 0;
    const secondGet = deferred<Response>();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
      if (url.includes("/session-mode")) {
        gets += 1;
        // 首读（host 空）返回缺证；host 落地后只允许一次新目标 GET，返回有效视图。
        if (gets === 1) return json(missingView());
        if (gets === 2) return json(codexView({ modeCurrent: "default" }));
        return secondGet.promise; // 若实现重复发起第二次，挂起不得吞掉 #2 的结果
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 4242 }} />);
    await screen.findByTestId("session-options-summary"); // 首读缺证 → 降级入口
    await waitFor(() => expect(gets).toBe(1));

    // 宿主身份晚到（同一轮会同时触发 identity-switch + 旧 revision effect）。
    await act(async () => {
      rememberConfirmedHostId("host-t13-round5");
    });
    await waitFor(() => expect(gets).toBe(2));
    await flush();
    // #2 的有效结果必须落地：入口从降级切到正常字段。
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    // 宿主晚到只应发一次新目标 GET；若实现重复发起，第二次挂起也不得吞掉 #2 结果。
    expect(gets).toBe(2);
    secondGet.resolve(new Response("gateway error", { status: 500 }));
    resetConfirmedHostIdForTests();
  });

  it("新目标首读在途时登记另一会话工具：无关 identityRevision 不触发第二 GET、不吞首读", async () => {
    resetConfirmedHostIdForTests();
    let gets = 0;
    const firstNewTarget = deferred<Response>();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-mode/switch")) throw new Error("unexpected POST");
      if (url.includes("/session-mode")) {
        gets += 1;
        if (gets === 1)
          return json({ ...codexView(), current: null, currentLabel: null, groups: [] });
        if (gets === 2) return firstNewTarget.promise; // 新目标首读挂起
        return new Response("unexpected second get", { status: 500 }); // 任何 #3 都是错误
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 4242 }} />);
    await waitFor(() => expect(gets).toBe(1));

    // 宿主晚到：发起新目标首读（view 仍为空，GET 挂起）。
    await act(async () => {
      rememberConfirmedHostId("host-t13-round6");
    });
    await waitFor(() => expect(gets).toBe(2));

    // 无关会话的工具登记使全局 identityRevision 递增；不得对当前目标再发 GET。
    await act(async () => {
      rememberSessionTool({
        hostId: "host-t13-round6",
        sessionId: "some-other-session",
        agentType: "claude",
      });
    });
    await flush();
    expect(gets).toBe(2);

    // 释放首读后有效结果必须落地（未被第二次 GET 作废）。
    await act(async () => {
      firstNewTarget.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    expect(gets).toBe(2);
    resetConfirmedHostIdForTests();
  });

  it("真正空视图同轮双读反例：首读 500 + 宿主晚到只能有一条新目标 GET", async () => {
    resetConfirmedHostIdForTests();
    let gets = 0;
    const newTargetGet = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode")) {
          gets += 1;
          if (gets === 1) return new Response("gateway error", { status: 500 });
          return newTargetGet.promise; // 新目标 GET 挂起；任何第二次都挂起
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 4242 }} />);
    await waitFor(() => expect(gets).toBe(1));

    await act(async () => {
      rememberConfirmedHostId("host-t13-round6-empty");
    });
    await waitFor(() => expect(gets).toBe(2));
    await flush();
    expect(gets).toBe(2); // 同一轮不得再发第三条

    await act(async () => {
      newTargetGet.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    resetConfirmedHostIdForTests();
  });

  it("①挂起→②失败处理完成→身份通知：③可发且落地（旧门不得挡补读）", async () => {
    resetConfirmedHostIdForTests();
    let gets = 0;
    const firstGet = deferred<Response>();
    const thirdGet = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode")) {
          gets += 1;
          if (gets === 1) return firstGet.promise; // ① 挂载首读挂起
          if (gets === 2) return new Response("gateway error", { status: 500 }); // ② 开窗读失败
          if (gets === 3) return thirdGet.promise; // ③ 身份通知后的必要补读
          return json(codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    await act(async () => {
      rememberConfirmedHostId("host-t13-round7");
    });
    const { rerender } = render(
      <TerminalSessionOptions
        session={{ id: SID_T13D, agentType: "codex", pid: 4242 }}
        refreshSignal={0}
      />
    );
    await waitFor(() => expect(gets).toBe(1));

    // 同步刷新 GET ②：同目标、较新读序，① 已被它作废；② 返回 500，view 仍空。
    await act(async () => {
      rerender(
        <TerminalSessionOptions
          session={{ id: SID_T13D, agentType: "codex", pid: 4242 }}
          refreshSignal={1}
        />
      );
    });
    await waitFor(() => expect(gets).toBe(2));
    await flush(); // 等 ② 的失败处理完成

    // 身份版本变化（无关登记即可）：必须发出 ③，不能被已失效的 ① 门挡住。
    await act(async () => {
      rememberSessionTool({
        hostId: "host-t13-round7",
        sessionId: "some-other-session",
        agentType: "claude",
      });
    });
    await waitFor(() => expect(gets).toBe(3));

    await act(async () => {
      thirdGet.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    // ① 的迟到响应也不得改写 ③ 的结果。
    await act(async () => {
      firstGet.resolve(json(codexView({ modeCurrent: "plan" })));
    });
    await flush();
    expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作");
    expect(gets).toBe(3);
    resetConfirmedHostIdForTests();
  });

  it("owner 在途首读票被阻挡：owner 结束后身份通知的必要补读可发并落地", async () => {
    resetConfirmedHostIdForTests();
    let gets = 0;
    const blockedFirst = deferred<Response>();
    const refetch = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode")) {
          gets += 1;
          if (gets === 1) return blockedFirst.promise; // 挂载首读，票被 owner 阻挡且一直挂起
          if (gets === 2) return refetch.promise; // owner 结束 + 身份通知后的必要补读
          return json(codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    await act(async () => {
      rememberConfirmedHostId("host-t13-round8-owner");
    });
    // 另一个写 owner 在途：首读票被阻挡；首读保持挂起，view 仍为空。
    const owner = beginSessionOptionOperation(SID_T13D, TERMINAL_MODE_OPERATION_CHANNEL);
    expect(owner).not.toBeNull();
    render(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 4242 }} />);
    await waitFor(() => expect(gets).toBe(1));
    if (owner === null) throw new Error("owner 必须取得写锁");

    // owner 结束不增加写版本：首读票此时已不可受理，但门未 stale、读序仍最新。
    finishSessionOptionOperation(owner);
    await act(async () => {
      rememberSessionTool({
        hostId: "host-t13-round8-owner",
        sessionId: "some-other-session",
        agentType: "claude",
      });
    });
    await waitFor(() => expect(gets).toBe(2));
    await act(async () => {
      refetch.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    blockedFirst.resolve(json(codexView({ modeCurrent: "plan" })));
    resetConfirmedHostIdForTests();
  });

  it("同目标旧 pairing epoch 的挂起 GET 不挡新 epoch 的必要补读", async () => {
    resetPairingEpochForTests();
    resetConfirmedHostIdForTests();
    let gets = 0;
    const staleEpochGet = deferred<Response>();
    const freshGet = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode")) {
          gets += 1;
          if (gets === 1) return staleEpochGet.promise; // 旧 epoch 首读挂起
          if (gets === 2) return freshGet.promise; // 新 epoch 补读
          return json(codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    await act(async () => {
      rememberConfirmedHostId("host-t13-round8-epoch");
    });
    render(<TerminalSessionOptions session={{ id: SID_T13D, agentType: "codex", pid: 4242 }} />);
    await waitFor(() => expect(gets).toBe(1));

    await act(async () => {
      advancePairingEpoch(); // 进入新配对代际，旧 epoch 的首读票已不能受理
    });
    await act(async () => {
      rememberSessionTool({
        hostId: "host-t13-round8-epoch",
        sessionId: "some-other-session",
        agentType: "claude",
      });
    });
    await waitFor(() => expect(gets).toBe(2));
    await act(async () => {
      freshGet.resolve(json(codexView({ modeCurrent: "default" })));
    });
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary").getAttribute("title")).toContain("操作")
    );
    staleEpochGet.resolve(json(codexView({ modeCurrent: "plan" })));
    resetConfirmedHostIdForTests();
    resetPairingEpochForTests();
  });

  it("等待重读期间用户 Tab 到取消：成功移除重读按钮后不抢焦", async () => {
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode")) {
          gets += 1;
          return json(gets <= 2 ? missingView() : codexView({ modeCurrent: "default" }));
        }
        throw new Error(`unexpected fetch: ${String(input)}`);
      })
    );
    const targetKey = keyFor(4242);
    act(() =>
      setSessionOptionNeedsRecheck(
        SID_T13D,
        TERMINAL_MODE_OPERATION_CHANNEL,
        0,
        true,
        undefined,
        ["mode"],
        { mode: "default" },
        targetKey
      )
    );
    const recheck = vi.fn(async () => true);
    render(
      <SessionOptionsSlot
        sessionId={SID_T13D}
        options={[
          option({
            key: "mode",
            current: "plan",
            choices: [
              { value: "plan", label: "计划" },
              { value: "default", label: "操作" },
            ],
          }),
        ]}
        onApply={async () => [{ key: "mode", state: "unknown" }]}
        onRecheck={recheck}
      />
    );
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-status");
    const button = within(sheet).getByTestId("session-options-recheck") as HTMLButtonElement;
    button.focus();
    fireEvent.click(button);
    // 等待期间用户把焦点移到「取消」——成功清除按钮后不得抢回 Sheet。
    const cancel = within(sheet).getByTestId("session-options-cancel");
    cancel.focus();
    await waitFor(() => expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull());
    expect(document.activeElement).toBe(cancel);
  });
});
