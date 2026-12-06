import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import i18n from "@/i18n";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_SESSION_PATH,
  type ActionReceipt,
  type CapabilityView,
  type ConnectionView,
  type ControlAction,
  type PendingView,
  type SessionView,
} from "@/lib/api/zcodeControl";
import { pinZhNavigator } from "./pinZhNavigator";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";

const SID = "session_0000000000000000000000000000000a";
const GEN = 3;
let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
afterEach(() => {
  cleanup();
  resetSessionOptionOperationsForTests();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const flag = (enabled: boolean) => ({ enabled, reasonCode: enabled ? null : "needs_evidence" });
const caps = (): CapabilityView => ({
  send: flag(true),
  singleSelect: flag(true),
  multiSelect: flag(true),
  freeText: flag(true),
  interrupt: flag(true),
  approvalReply: flag(true),
  model: flag(true),
  thoughtLevel: flag(true),
  queueEdit: flag(false),
  queueNow: flag(false),
  queueResume: flag(false),
  mode: flag(true),
});
const connection = (): ConnectionView => ({
  state: "paired",
  generation: GEN,
  reasonCode: null,
  deviceLabel: "Synthetic",
});
const session = (): SessionView => ({
  sessionId: SID,
  generation: GEN,
  revision: 4,
  ready: true,
  pending: [],
  control: { activeWorks: [] },
  selection: {
    provider: "a",
    model: "m",
    thought: "low",
    models: [{ modelId: "m", thoughtLevels: ["low"] }],
    mode: { rawMode: "build", planEnabled: false, effectiveMode: "build" },
  },
  capabilities: caps(),
});
const pending = (): PendingView => ({
  interactionId: "int_00000000000000000000000000000001",
  kind: "userInput",
  anchorRowId: 7,
  toolCallId: "call_00000000000000000000000000000001",
  createdAt: 1760000000000,
  summary: null,
  toolName: "AskUserQuestion",
  schemaInteraction: "AskUserQuestion",
  sensitive: false,
  autoResolution: false,
  autoResolutionState: null,
  questions: [
    {
      header: "下一步",
      questionText: "继续实现吗？",
      options: [
        { value: "continue", label: "继续", description: null, preview: null },
        { value: "stop", label: "停止", description: null, preview: null },
      ],
      multiSelect: false,
      freeTextAllowed: false,
    },
  ],
  options: [],
  detail: null,
  answerable: true,
  planApproval: false,
  detailTruncated: false,
});
const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });

function install(sessionView: () => SessionView = session) {
  const posts: { actionId: string; action: ControlAction }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(sessionView());
      if (url.startsWith("/m/api/v1/zcode/local-queue?"))
        return json({
          sessionId: SID,
          version: 0,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
        posts.push(body);
        return json({
          actionId: body.actionId,
          sessionId: SID,
          generation: GEN,
          state: "accepted",
          reasonCode: null,
        } satisfies ActionReceipt);
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  return posts;
}

describe("ZcodeModeControl", () => {
  it.each([
    ["zh", "当前 ZCode 版本尚未收录该能力，等待版本核验", "该操作还需终端侧确认，请在终端处理"],
    [
      "en",
      "This ZCode build has not been verified for this capability yet.",
      "This action still needs confirmation in the terminal — continue there",
    ],
  ])(
    "shows the version verification hint for needs_evidence in %s",
    async (language, hint, staleCopy) => {
      await i18n.changeLanguage(language);
      try {
        install(() => {
          const view = session();
          view.capabilities.mode = { enabled: false, reasonCode: "needs_evidence" };
          return view;
        });
        render(<ZcodeControlPanel sessionId={SID} />);
        fireEvent.click(await screen.findByTestId("session-options-summary"));
        const sheet = await screen.findByTestId("session-options-sheet");
        // 只核对协作模式不可用行：同屏其他 reason（如 unsupported_protocol）可能
        // 合法包含「请在终端处理」，全局反向断言会误伤。
        const modeRow = within(sheet).getByTestId("session-option-unavailable-zcode.collaboration");
        expect(modeRow).toHaveTextContent(hint);
        expect(modeRow).not.toHaveTextContent(staleCopy);
      } finally {
        cleanup();
        await i18n.changeLanguage("zh");
      }
    }
  );

  it("contemporary_pending_mounts_exactly_one_actionable_card_without_early_writes", async () => {
    const posts = install(() => ({ ...session(), pending: [pending()] }));
    render(<ZcodeControlPanel sessionId={SID} />);

    expect((await screen.findAllByTestId("zcode-pending-card")).length).toBe(1);
    expect(screen.getByTestId("zcode-answer-options")).toBeVisible();
    expect(screen.getByTestId("zcode-pending-option-0")).toBeEnabled();
    expect(posts).toHaveLength(0);
  });

  it("legacy_edit_current_can_switch_to_a_legal_target_without_targeting_edit", async () => {
    const posts = install(() => {
      const view = session();
      view.selection.mode = { rawMode: "edit", planEnabled: true, effectiveMode: "edit" };
      return view;
    });
    render(<ZcodeControlPanel sessionId={SID} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const select = within(sheet).getByTestId(
      "session-option-select-zcode.collaboration"
    ) as HTMLSelectElement;
    expect(within(select).queryByRole("option", { name: "自动编辑" })).toBeNull();
    fireEvent.change(select, { target: { value: "plan" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0].action).toMatchObject({ kind: "mode", mode: "plan" });
    expect(
      posts.some((entry) => entry.action.kind === "mode" && entry.action.mode === "edit")
    ).toBe(false);
  });

  it("full_access_cancel_sends_nothing_and_confirm_sends_one_mode_action", async () => {
    const posts = install();
    render(<ZcodeControlPanel sessionId={SID} />);
    // UI-3：模式字段只在同一个 Sheet 内编辑。
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const modeSelect = within(sheet).getByTestId(
      "session-option-select-zcode.collaboration"
    ) as HTMLSelectElement;
    await waitFor(() => expect(modeSelect.value).toBe("build"));
    fireEvent.change(modeSelect, { target: { value: "yolo" } });
    const apply = within(sheet).getByTestId("session-options-apply") as HTMLButtonElement;
    await waitFor(() => expect(apply).not.toBeDisabled());
    fireEvent.click(apply);
    const confirm = await screen.findByTestId("session-options-widen-confirm");
    fireEvent.click(within(confirm).getByTestId("session-options-widen-confirm-no"));
    expect(posts).toHaveLength(0);

    fireEvent.change(modeSelect, { target: { value: "yolo" } });
    await waitFor(() => expect(apply).not.toBeDisabled());
    fireEvent.click(apply);
    const confirm2 = await screen.findByTestId("session-options-widen-confirm");
    fireEvent.click(within(confirm2).getByTestId("session-options-widen-confirm-yes"));
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0].action).toMatchObject({
      kind: "mode",
      sessionId: SID,
      generation: GEN,
      mode: "yolo",
      confirmFullAccess: true,
    });
  });

  it("mode_ack_does_not_optimistically_change_confirmed_label", async () => {
    install();
    render(<ZcodeControlPanel sessionId={SID} />);
    const summary = await screen.findByTestId("session-options-summary");
    // 初始摘要取新鲜 mode 投影（build = 变更前确认）。
    await waitFor(() => expect(summary.textContent).toContain("变更前确认"));
    fireEvent.click(summary);
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.collaboration"), {
      target: { value: "plan" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    const status = await within(sheet).findByTestId("session-options-status");
    expect(status).not.toHaveTextContent(i18n.t("mobile.sessionOptions.writeConfirmed"));
    expect(screen.queryByTestId("zcode-action-status")).toBeNull();
    // 回执 accepted ≠ 配置已生效：摘要仍取新鲜 mode 投影（旧值），不乐观改名。
    const after = screen.getByTestId("session-options-summary");
    expect(after.textContent).toContain("变更前确认");
    expect(after.textContent).not.toContain("计划");
  });
});
