import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import ModeBar from "@/mobile/ModeBar";
import { TerminalSessionOptions } from "@/mobile/SessionOptions";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import {
  TERMINAL_MODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  finishSessionOptionOperation,
  isSessionOptionOperationBusy,
  resetSessionOptionOperationsForTests,
  sessionOptionNeedsRecheck,
  sessionOptionRecheckRevision,
  setSessionOptionNeedsRecheck,
} from "@/mobile/session-option-operations";
import { pinZhNavigator } from "./pinZhNavigator";

const SID = "session_0000000000000000000000000000000a";
const session = { id: SID, pid: 1711, agentType: "codex", title: "测试会话" };
const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
function view(current: "plan" | "default" = "plan") {
  return {
    tool: "codex",
    current,
    currentLabel: current === "plan" ? "计划" : "操作",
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
        current,
        currentLabel: current === "plan" ? "计划" : "操作",
        tiers: [
          { mode: "plan", label: "计划", selectable: true },
          { mode: "default", label: "操作", selectable: true },
        ],
        legacy: [],
      },
    ],
  };
}
function twoAxisView() {
  const base = view();
  return {
    ...base,
    structure: "twoAxis",
    groups: [
      ...base.groups,
      {
        id: "permission",
        label: "权限",
        step: false,
        readback: true,
        layout: "picker",
        current: "default",
        currentLabel: "默认",
        tiers: [
          { mode: "default", label: "默认", selectable: true },
          { mode: "readOnly", label: "只读", selectable: true },
        ],
        legacy: [],
      },
    ],
  };
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  let reject!: (reason: unknown) => void;
  const rejected = new Promise<T>((_, r) => {
    reject = r;
  });
  return { promise: Promise.race([promise, rejected]), resolve, reject };
}
let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
beforeEach(() => {
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
  rememberConfirmedHostId("test-host");
});
afterEach(() => {
  resetConfirmedHostIdForTests();
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function open() {
  fireEvent.click(await screen.findByTestId("session-options-summary"));
  const sheet = await screen.findByTestId("session-options-sheet");
  await waitFor(() =>
    expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
  );
  return sheet;
}
function editAndApply(sheet: HTMLElement) {
  fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
    target: { value: "default" },
  });
  fireEvent.click(within(sheet).getByTestId("session-options-apply"));
}

describe("C08 终端 Sheet 核对所有权", () => {
  it("ModeBar 已写阶段失败（writtenStage=enqueued）→ 保锁并显示阶段文案", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "QUEUE_ESC_FAIL: Esc 直插失败",
            writtenStage: "enqueued",
            releaseWarning: null,
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    // 已写：必须登记核对锁，且错误提示带阶段文案（不压平）
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    await waitFor(() =>
      expect(screen.getByTestId("mode-error").textContent).toContain("已进入终端队列")
    );
  });

  it("ModeBar macOS 不确定（writtenStage/releaseWarning 全 null 但 deliveryFact=possibly_delivered）→ 必须保锁", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_FOCUS_DRIFT_UNCERTAIN: 操作可能已送达，请先核对终端",
            writtenStage: null,
            releaseWarning: null,
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
  });

  it("ModeBar 旧后端（无 deliveryFact，仅 INJECT_ATTACH_RELEASE_FAILED）→ 保守保锁", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_ATTACH_RELEASE_FAILED: 终端控制台复位失败",
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
  });

  it("ModeBar 初选后失败（selected）→ 保锁但不要求目标档（核对到离开基线即可解锁）", async () => {
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_MANUAL_CHECK: 确认框肯定项定位丢失",
            writtenStage: "selected",
            releaseWarning: null,
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          // 初选后终端仍停在原档（计划）→ 相对解锁条件满足（离开基线前允许）
          return json(view("plan"));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    // 核对：读回仍是原档（非目标 default）也应能解锁（不因未提交阶段死锁）
    const recheck = await screen.findByRole("button", { name: /重新核对/ });
    fireEvent.click(recheck);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
  });

  it("ModeBar Kimi 导航后失败（selected）→ 保锁且可相对解锁", async () => {
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_MANUAL_CHECK: 导航后未见目标档",
            writtenStage: "selected",
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view("plan"));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={{ ...session, agentType: "kimi" }} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    const recheck = await screen.findByRole("button", { name: /重新核对/ });
    fireEvent.click(recheck);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
  });

  it("ModeBar 预写阶段释放失败（结构化全 null）→ 不上核对锁，按钮保持可重试", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error:
              "INJECT_ATTACH_RELEASE_FAILED: 起始控制台释放连续失败（0x00001234），附加态不确定",
            writtenStage: null,
            releaseWarning: null,
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    // 明确零写：不登记核对锁、不出现「重新核对」独占入口
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    expect(screen.queryByRole("button", { name: /重新核对/ })).toBeNull();
  });

  it("Sheet macOS 不确定（结构化全 null 但 deliveryFact=possibly_delivered）→ 保锁并显示未确认", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_FOCUS_DRIFT_UNCERTAIN: 操作可能已送达，请先核对终端",
            writtenStage: null,
            releaseWarning: null,
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    const status = await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(within(sheet).getByTestId("session-options-recheck")).toBeTruthy();
    expect(status).toHaveTextContent("结果未知");
  });

  it("Sheet 初选后失败（selected）→ 保锁，但核对到原档即可解锁（不死锁）", async () => {
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_MANUAL_CHECK: 确认框肯定项定位丢失",
            writtenStage: "selected",
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view()); // 仍是原档（计划）——相对解锁条件应满足
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    const recheck = within(sheet).getByTestId("session-options-recheck");
    fireEvent.click(recheck);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    // 核对只读、绝不重放提交：本用例全程仅一次 POST。
    expect(posts).toBe(1);
  });

  it("P1 反例（Sheet）：提交状态未知 + 无基线，读到旧档不解锁，读到目标档才解锁", async () => {
    let posts = 0;
    let gets = 0;
    /** 显式核对后屏读值：先旧档（plan），再目标档（default）。 */
    let screenLevel: "plan" | "default" = "plan";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          // 提交状态未知（无阶段记录）但可能已送达：核对策略 = unknown。
          return json({
            status: "failed",
            error: "INJECT_FOCUS_DRIFT_UNCERTAIN: 操作可能已送达，请先核对终端",
            writtenStage: null,
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view(screenLevel));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    // 第一次核对：只读到旧档（plan）——无基线不能仅凭旧档解锁（防误重发）。
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await act(async () => {});
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
    // 第二次核对：读到本次目标档（default）——提交确实落地的强证据，解锁。
    screenLevel = "default";
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("P1 反例（ModeBar）：提交状态未知 + 无基线，读到旧档不解锁，读到目标档才解锁", async () => {
    let posts = 0;
    let gets = 0;
    let screenLevel: "plan" | "default" = "plan";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_FOCUS_DRIFT_UNCERTAIN: 操作可能已送达，请先核对终端",
            writtenStage: null,
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view(screenLevel));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    // 第一次核对：只读到旧档——锁必须保留。
    const first = await screen.findByRole("button", { name: /重新核对/ });
    fireEvent.click(first);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await act(async () => {});
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    // 第二次核对：读到目标档——解锁。
    screenLevel = "default";
    const second = await screen.findByRole("button", { name: /重新核对/ });
    await waitFor(() => expect(second).toBeEnabled());
    fireEvent.click(second);
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("P1 反例（ModeBar · POST 响应丢失）：无基线时旧档不解锁，目标档才解锁", async () => {
    let posts = 0;
    let gets = 0;
    let screenLevel: "plan" | "default" = "plan";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          // 网络层异常：请求可能已送达，但响应丢失（无任何写事实字段）。
          throw new TypeError("network down");
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view(screenLevel));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    // 第一次核对只读到旧档：POST 异常路径必须按 unknown 上锁，旧档不解锁。
    const first = await screen.findByRole("button", { name: /重新核对/ });
    fireEvent.click(first);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await act(async () => {});
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    // 读到目标档 = 提交确实落地 → 解锁。
    screenLevel = "default";
    const second = await screen.findByRole("button", { name: /重新核对/ });
    await waitFor(() => expect(second).toBeEnabled());
    fireEvent.click(second);
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("P1 反例（Sheet · POST 响应丢失）：无基线时旧档不解锁，目标档才解锁", async () => {
    let posts = 0;
    let gets = 0;
    let screenLevel: "plan" | "default" = "plan";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view(screenLevel));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await act(async () => {});
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    screenLevel = "default";
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("P1 反例（Sheet · 仅清理 Esc 已写 + 复位失败）：cleanup 阶段按未提交上锁，权威原档即可解锁", async () => {
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          // 只写了清理 Esc（未选档/未提交）+ 已捕获复位故障；随后读屏超时失败。
          return json({
            status: "failed",
            error: "INJECT_NO_SCREEN: 清理后读屏超时",
            writtenStage: "cleanup",
            releaseWarning:
              "INJECT_ATTACH_RELEASE_FAILED: 已写入但终端控制台复位失败（0x00001234），附加态不确定——请人工核对终端",
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view("plan")); // 权威原档：清理动作没有改变权限档
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    const status = await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    // 复位警告与清理阶段都必须如实可见（不被错误码本地化压平）
    expect(status).toHaveTextContent("已发送关闭/清理按键（尚未选档）");
    expect(status).toHaveTextContent("复位异常");
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    // cleanup = 明确未提交：核对读到权威原档即可恢复（不死锁）。
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("P1 反例（Sheet · 最终确认键底层部分写）：final_uncertain 按提交未知核对，旧档不解锁", async () => {
    let posts = 0;
    let gets = 0;
    let screenLevel: "plan" | "default" = "plan";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          // 最终确认键已写入但随后缓冲查询失败：编排保持可能写事实与
          // final_uncertain 阶段（不能沿用 selected 让旧档解锁）。
          return json({
            status: "failed",
            error: "INJECT_TIMEOUT: 注入超时（总预算耗尽），请重试",
            writtenStage: "final_uncertain",
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view(screenLevel));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    const status = await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    // 阶段文案必须如实说明最终确认键可能已发出
    expect(status).toHaveTextContent("最终确认键可能已发出");
    expect(within(sheet).getByTestId("session-options-recheck")).toBeTruthy();
    // 第一次核对只读到旧档：不得解锁（提交未知，不能当未提交）
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await act(async () => {});
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    // 读到目标档 = 提交确实落地 → 解锁
    screenLevel = "default";
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("P1 反例（ModeBar · 最终确认键底层部分写）：final_uncertain 旧档不解锁，目标档才解锁", async () => {
    let posts = 0;
    let gets = 0;
    let screenLevel: "plan" | "default" = "plan";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_TIMEOUT: 注入超时（总预算耗尽），请重试",
            writtenStage: "final_uncertain",
            deliveryFact: "possibly_delivered",
          });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view(screenLevel));
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    const first = await screen.findByRole("button", { name: /重新核对/ });
    fireEvent.click(first);
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    await act(async () => {});
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    screenLevel = "default";
    const second = await screen.findByRole("button", { name: /重新核对/ });
    await vi.waitFor(() => expect(second).toBeEnabled());
    fireEvent.click(second);
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
  });

  it("Sheet 旧后端（无 deliveryFact，仅 INJECT_ATTACH_RELEASE_FAILED）→ 保守保锁", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({
            status: "failed",
            error: "INJECT_ATTACH_RELEASE_FAILED: 终端控制台复位失败",
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
  });

  it("Sheet 预写阶段失败（writtenStage/releaseWarning 均 null）→ 明确零写、不上核对锁、可重试", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          // 投递前释放失败：结构化字段都是 null —— 必须按零写处理
          return json({
            status: "failed",
            error:
              "INJECT_ATTACH_RELEASE_FAILED: 起始控制台释放连续失败（0x00001234），附加态不确定",
            writtenStage: null,
            releaseWarning: null,
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    const status = await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    // 明确零写：不得登记核对锁（否则用户无法重试）
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    expect(status).not.toHaveTextContent("结果未知");
  });

  it("Sheet 写失败带 writtenStage（已写阶段）→ 登记核对锁并展示阶段 + 防重", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          // 结构化失败回执：已写阶段 enqueued + 独立复位警告
          return json({
            status: "failed",
            error: "QUEUE_ESC_FAIL: Esc 直插失败",
            writtenStage: "enqueued",
            releaseWarning: "INJECT_ATTACH_RELEASE_FAILED: 附加态不确定",
          });
        }
        if (url.includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    const status = await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    // 已写事实必须可见：阶段文案 + 「结果未知」防重，不得按普通零写失败结算
    expect(status).toHaveTextContent("已进入终端队列");
    expect(status).toHaveTextContent("结果未知");
    // 核对锁已登记（第二入口不得绕过核对直接再写）
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(within(sheet).getByTestId("session-options-recheck")).toBeTruthy();
  });

  it("写前回读耗尽预算后不发 POST", async () => {
    let gets = 0;
    let posts = 0;
    let expired = false;
    const realNow = Date.now.bind(Date);
    vi.spyOn(Date, "now").mockImplementation(() => realNow() + (expired ? 20_000 : 0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          gets++;
          const response = json(view());
          if (gets === 3) {
            const parse = response.json.bind(response);
            response.json = async () => {
              const result = await parse();
              expired = true;
              return result;
            };
          }
          return response;
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    // 预算在首个 POST 之前耗尽 = 明确零写：不建未决、不显示结果未知。
    expect(posts).toBe(0);
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("未提交");
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
  });
  it("首步后预算耗尽时不发第二步 POST", async () => {
    let posts = 0;
    let gets = 0;
    let expired = false;
    const realNow = Date.now.bind(Date);
    vi.spyOn(Date, "now").mockImplementation(() => realNow() + (expired ? 20_000 : 0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          const next = twoAxisView();
          if (gets >= 4) next.groups[0] = { ...next.groups[0], current: "default" };
          const response = json(next);
          if (gets === 4) {
            const parse = response.json.bind(response);
            response.json = async () => {
              const result = await parse();
              expired = true;
              return result;
            };
          }
          return response;
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true)
    );
    expect(posts).toBe(1);
  });
  it("旧配对 POST 未返回时新配对按钮可用并能发送新写入", async () => {
    const oldPost = deferred<Response>();
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return posts === 1 ? oldPost.promise : json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          gets++;
          return json(view());
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    act(() => {
      advancePairingEpoch();
    });
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(2));
    const button = await screen.findByTestId("mode-switch-mode-default");
    expect.soft(button).toBeEnabled();
    fireEvent.click(button);
    await act(async () => {});
    expect.soft(posts).toBe(2);
    await act(async () => {
      oldPost.resolve(json({ status: "key_sent", verified: true }));
    });
  });

  it("旧会话 POST 网络失败迟到时不向新会话上报错误", async () => {
    const sidB = "session_0000000000000000000000000000000b";
    const oldPost = deferred<Response>();
    const receipts = vi.fn();
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return oldPost.promise;
        }
        if (url.includes("/session-mode"))
          return json(view(url.includes(sidB) ? "default" : "plan"));
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    const mounted = render(<ModeBar session={session} onReceiptChange={receipts} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    mounted.rerender(
      <ModeBar session={{ ...session, id: sidB, pid: 1712 }} onReceiptChange={receipts} />
    );
    await waitFor(() => expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作"));
    receipts.mockClear();
    await act(async () => {
      oldPost.reject(new TypeError("旧会话网络失败"));
    });
    expect(receipts).not.toHaveBeenCalled();
    expect(screen.queryByTestId("mode-error")).toBeNull();
    expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作");
  });

  it("ModeBar 仅推进配对代际便自动隐藏旧值并重读", async () => {
    const newRead = deferred<Response>();
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (!String(input).includes("/session-mode"))
          throw new Error(`unexpected fetch ${String(input)}`);
        gets++;
        return gets === 1 ? json(view()) : newRead.promise;
      })
    );
    render(<ModeBar session={session} />);
    expect(await screen.findByTestId("mode-current-mode")).toHaveTextContent("计划");
    act(() => {
      advancePairingEpoch();
    });
    await waitFor(() => expect(gets).toBe(2));
    expect(screen.queryByTestId("mode-current-mode")).toBeNull();
    await act(async () => {
      newRead.resolve(json(view("default")));
    });
    expect(await screen.findByTestId("mode-current-mode")).toHaveTextContent("操作");
  });

  it("旧配对核对在途时换代，新配对的锁仍可核对且不受旧回读影响", async () => {
    const oldRead = deferred<Response>();
    const newRead = deferred<Response>();
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (!String(input).includes("/session-mode"))
          throw new Error(`unexpected fetch ${String(input)}`);
        gets++;
        if (gets === 2) return oldRead.promise;
        if (gets === 4) return newRead.promise;
        return json(view(gets >= 3 ? "default" : "plan"));
      })
    );
    act(() =>
      setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, 0, true, undefined, [
        "mode",
      ])
    );
    render(<ModeBar session={session} />);
    await screen.findByTestId("mode-bar");
    fireEvent.click(screen.getByRole("button", { name: /重新核对/ }));
    await waitFor(() => expect(gets).toBe(2));
    act(() => {
      const epoch = advancePairingEpoch();
      setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, epoch, true, undefined, [
        "mode",
      ]);
    });
    await waitFor(() => expect(gets).toBe(3));
    const recheck = await screen.findByRole("button", { name: /重新核对/ });
    await waitFor(() => expect(recheck).toBeEnabled());
    fireEvent.click(recheck);
    await waitFor(() => expect(gets).toBe(4));
    await act(async () => {
      oldRead.resolve(json(view()));
    });
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(recheck).toBeDisabled();
    await act(async () => {
      newRead.resolve(json(view("default")));
    });
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作");
  });

  it("ModeBar 的 A POST 迟到后不能使已在途的 B 首读失效", async () => {
    const sidB = "session_0000000000000000000000000000000b";
    const aPost = deferred<Response>();
    const bRead = deferred<Response>();
    let posts = 0;
    let bGets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return aPost.promise;
        }
        if (url.includes("/session-mode")) {
          if (url.includes(sidB)) {
            bGets++;
            return bRead.promise;
          }
          return json(view());
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    const mounted = render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(posts).toBe(1));
    mounted.rerender(<ModeBar session={{ ...session, id: sidB, pid: 1712 }} />);
    await waitFor(() => expect(bGets).toBe(1));
    await act(async () => {
      aPost.resolve(json({ status: "key_sent", verified: true }));
    });
    await act(async () => {
      bRead.resolve(json(view("default")));
    });
    await waitFor(() => expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作"));
  });

  it("ModeBar 同会话换配对后隐藏旧视图并加载新配对状态", async () => {
    const newRead = deferred<Response>();
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (!String(input).includes("/session-mode"))
          throw new Error(`unexpected fetch ${String(input)}`);
        gets++;
        return gets === 1 ? json(view()) : newRead.promise;
      })
    );
    const mounted = render(<ModeBar session={session} />);
    expect(await screen.findByTestId("mode-current-mode")).toHaveTextContent("计划");
    act(() => {
      advancePairingEpoch();
    });
    mounted.rerender(<ModeBar session={session} />);
    expect.soft(screen.queryByTestId("mode-current-mode")).toBeNull();
    expect.soft(screen.queryByTestId("mode-switch-mode-default")).toBeNull();
    await act(async () => {
      newRead.resolve(json(view("default")));
    });
    await waitFor(() => expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作"));
    expect(gets).toBe(2);
  });

  it("ModeBar 换会话后 A 写后迟到回读不覆盖 B 的显示", async () => {
    const sidB = "session_0000000000000000000000000000000b";
    const oldRead = deferred<Response>();
    let aGets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          if (url.includes(sidB)) return json(view("default"));
          aGets++;
          return aGets === 2 ? oldRead.promise : json(view());
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    const mounted = render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByTestId("mode-switch-mode-default"));
    await waitFor(() => expect(aGets).toBe(2));
    expect(posts).toBe(1);
    mounted.rerender(<ModeBar session={{ ...session, id: sidB, pid: 1712 }} />);
    await waitFor(() => expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作"));
    await act(async () => {
      oldRead.resolve(json(view()));
    });
    expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作");
  });

  it("ModeBar 换会话后 B 首读未返回时不展示 A 的切换按钮", async () => {
    const sidB = "session_0000000000000000000000000000000b";
    const bRead = deferred<Response>();
    let bGets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (!url.includes("/session-mode")) throw new Error(`unexpected fetch ${url}`);
        if (url.includes(sidB)) {
          bGets++;
          return bRead.promise;
        }
        return json(view());
      })
    );
    const mounted = render(<ModeBar session={session} />);
    expect(await screen.findByTestId("mode-switch-mode-default")).toBeVisible();
    mounted.rerender(<ModeBar session={{ ...session, id: sidB, pid: 1712 }} />);
    await waitFor(() => expect(bGets).toBe(1));
    expect.soft(screen.queryByTestId("mode-switch-mode-default")).toBeNull();
    expect.soft(screen.queryByTestId("mode-switch-mode-plan")).toBeNull();
    await act(async () => {
      bRead.resolve(json(view("default")));
    });
    expect(await screen.findByTestId("mode-current-mode")).toHaveTextContent("操作");
  });

  it("同一 ModeBar 实例切换 A 到 B 后，A 的迟到核对不覆盖 B 或解除其锁", async () => {
    const sidB = "session_0000000000000000000000000000000b";
    const oldRecheck = deferred<Response>();
    let aGets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (!url.includes("/session-mode")) throw new Error(`unexpected fetch ${url}`);
        if (url.includes(sidB)) return json(view("default"));
        aGets++;
        return aGets === 2 ? oldRecheck.promise : json(view());
      })
    );
    act(() => {
      setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, 0, true, undefined, [
        "mode",
      ]);
      setSessionOptionNeedsRecheck(sidB, TERMINAL_MODE_OPERATION_CHANNEL, 0, true, undefined, [
        "mode",
      ]);
    });
    const mounted = render(<ModeBar session={session} />);
    await screen.findByTestId("mode-current-mode");
    fireEvent.click(screen.getByRole("button", { name: /重新核对/ }));
    await waitFor(() => expect(aGets).toBe(2));
    mounted.rerender(<ModeBar session={{ ...session, id: sidB, pid: 1712 }} />);
    await waitFor(() => expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作"));
    await act(async () => {
      oldRecheck.resolve(json(view()));
    });
    expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作");
    expect(sessionOptionNeedsRecheck(sidB, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(screen.getByRole("button", { name: /重新核对/ })).toBeEnabled();
  });

  it("ModeBar 首读晚于显式核对返回时不得覆盖核对得到的新值", async () => {
    const initialRead = deferred<Response>();
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (!String(input).includes("/session-mode"))
          throw new Error(`unexpected fetch ${String(input)}`);
        gets++;
        return gets === 1 ? initialRead.promise : json(view("default"));
      })
    );
    act(() =>
      setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, 0, true, undefined, [
        "mode",
      ])
    );
    render(<ModeBar session={session} />);
    fireEvent.click(await screen.findByRole("button", { name: /重新核对/ }));
    await waitFor(() => expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作"));
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    await act(async () => {
      initialRead.resolve(json(view()));
    });
    expect(screen.getByTestId("mode-current-mode")).toHaveTextContent("操作");
  });

  it.each(["读取失败", "不支持"] as const)(
    "ModeBar 首读%s时仍可重新核对并恢复写入",
    async (failure) => {
      let gets = 0;
      let posts = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          if (String(input).includes("/session-mode/switch")) {
            posts++;
            return json({ status: "key_sent", verified: true });
          }
          if (String(input).includes("/session-mode")) {
            gets++;
            if (gets === 1 && failure === "读取失败") return new Response("error", { status: 500 });
            if (gets === 1) return json({ ...twoAxisView(), switchKind: "unsupported" });
            return json(twoAxisView());
          }
          throw new Error(`unexpected fetch ${String(input)}`);
        })
      );
      act(() =>
        setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, 0, true, undefined, [
          "mode",
        ])
      );
      render(<ModeBar session={session} />);
      const recheck = await screen.findByRole("button", { name: /重新核对/ });
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      if (failure === "不支持") {
        // 根因回归（Task 13 后续修正）：首读不支持落地后必须**复用同一个重读按钮节点**。
        // 若两态的 JSX 树形状不同，React 会换节点，首读前拿到的按钮引用变成游离节点，
        // 点击静默丢失 → 未决锁不解锁、后续写入被永久阻断。
        await waitFor(() =>
          expect(screen.getByTestId("mode-bar").getAttribute("data-recheck-kind")).toBe(
            "unsupported"
          )
        );
        expect(recheck.isConnected).toBe(true);
        expect(screen.getByTestId("session-options-recheck")).toBe(recheck);
      }
      fireEvent.click(recheck);
      await waitFor(() =>
        expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
      );
      fireEvent.click(await screen.findByTestId("mode-switch-permission-readOnly"));
      await waitFor(() => expect(posts).toBe(1));
    }
  );

  it.each(["读取失败", "缺少待核对字段", "空分组"] as const)(
    "ModeBar 显式核对%s时保留锁，成功重试后恢复写入",
    async (failure) => {
      let gets = 0;
      let posts = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          if (String(input).includes("/session-mode/switch")) {
            posts++;
            return json({ status: "key_sent", verified: true });
          }
          if (String(input).includes("/session-mode")) {
            gets++;
            if (gets === 2 && failure === "读取失败") return new Response("error", { status: 500 });
            const next = twoAxisView();
            if (gets === 2 && failure === "缺少待核对字段")
              next.groups = next.groups.filter((group) => group.id !== "mode");
            if (gets === 2 && failure === "空分组") next.groups = [];
            return json(next);
          }
          throw new Error(`unexpected fetch ${String(input)}`);
        })
      );
      act(() =>
        setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, 0, true, undefined, [
          "mode",
        ])
      );
      render(<ModeBar session={session} />);
      // 首读落地会把「待核对骨架」分支替换成「完整视图」分支——两棵 JSX 树不同，
      // 核对按钮节点随之被 React 替换；骨架期缓存的按钮引用在分支切换后是**游离
      // 节点**，点击不会冒泡到 React 根、静默丢失（四文件并发时实测偶发：第二次
      // 核对点击丢失，锁一直 true，单条重跑因时序不同而通过）。先等首读提交完整
      // 视图（二维组结构），再取当前挂载的活按钮。
      await waitFor(() =>
        expect(screen.getByTestId("mode-bar").getAttribute("data-structure")).toBe("twoAxis")
      );
      const recheck = within(screen.getByTestId("mode-bar")).getByTestId("session-options-recheck");
      fireEvent.click(recheck);
      await waitFor(() => expect(gets).toBe(2));
      await waitFor(() => expect(recheck).toBeEnabled());
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      fireEvent.click(screen.getByTestId("mode-switch-permission-readOnly"));
      await act(async () => {});
      expect(posts).toBe(0);
      // 重试点击必须点在**当前挂载**的按钮上；若中途分支换过节点，这里立即暴露，
      // 而不是像点击游离节点那样静默丢事件。
      expect(screen.getByTestId("session-options-recheck")).toBe(recheck);
      fireEvent.click(recheck);
      await waitFor(() =>
        expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
      );
      fireEvent.click(screen.getByTestId("mode-switch-permission-readOnly"));
      await waitFor(() => expect(posts).toBe(1));
    }
  );

  it("UI-3：写后回读降级为 toggle 仍保持同一 Sheet；显式核对解锁后可在 Sheet 内切换", async () => {
    let degraded = false;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          if (posts === 1) throw new TypeError("network down");
          return json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) {
          const next = view();
          if (degraded) next.groups[0] = { ...next.groups[0], layout: "toggle" };
          // 写入可能已在终端生效但回执丢失：POST 之后的读取都读到本次目标档
          // （核对据此解锁；旧值/记忆不得解锁）。
          if (posts > 0)
            next.groups[0] = {
              ...next.groups[0],
              current: "default",
              currentLabel: "操作",
            };
          return json(next);
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-recheck");
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    degraded = true;
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    // 单入口：回读降级为 toggle 也不退回 ModeBar。
    fireEvent.click(screen.getByTestId("session-options-summary"));
    expect(screen.queryByTestId("mode-bar")).toBeNull();
    const nextSheet = await screen.findByTestId("session-options-sheet");
    const recheck = within(nextSheet).getByTestId("session-options-recheck");
    fireEvent.click(recheck);
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    // 核对确认 default 已生效；切换另一档仍须在 Sheet 内显式 Apply，才产生第二次 POST。
    expect(
      within(nextSheet)
        .getByTestId("session-option-toggle-mode-default")
        .getAttribute("aria-checked")
    ).toBe("true");
    fireEvent.click(within(nextSheet).getByTestId("session-option-toggle-mode-plan"));
    fireEvent.click(within(nextSheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(2));
  });

  it("双字段末读只缺已确认首字段：逐字段结算，已确认项不重复列入未决", async () => {
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: posts === 1 });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          const next = twoAxisView();
          if (gets >= 4)
            next.groups[0] = { ...next.groups[0], current: "default", currentLabel: "操作" };
          if (gets >= 5) {
            next.groups[1] = { ...next.groups[1], current: "readOnly", currentLabel: "只读" };
            next.groups = next.groups.filter((group) => group.id !== "mode");
          }
          return json(next);
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(5));
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(2);
    // mode 已由步间回读独立确认、permission 末读命中目标 → 无「可能已写未确认」项，
    // 不得把已确认字段再次列入待核对（末读缺该组也不改变其已确认结论）。
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    expect(within(sheet).queryByTestId("session-option-select-mode")).toBeNull();
  });

  it("UI-3：未知写入后回读降级仍只有同一 Sheet；待核对锁阻止再次 POST", async () => {
    let degraded = false;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          if (posts === 1) throw new TypeError("network down");
          return json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) {
          const next = view();
          if (degraded) next.groups[0] = { ...next.groups[0], layout: "toggle" };
          // 写入可能已在终端生效但回执丢失：POST 之后的读取都读到本次目标档
          // （核对据此解锁；旧值/记忆不得解锁）。
          if (posts > 0)
            next.groups[0] = {
              ...next.groups[0],
              current: "default",
              currentLabel: "操作",
            };
          return json(next);
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-recheck");
    expect(posts).toBe(1);
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    degraded = true;
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    fireEvent.click(screen.getByTestId("session-options-summary"));
    expect(screen.queryByTestId("mode-bar")).toBeNull();
    const nextSheet = await screen.findByTestId("session-options-sheet");
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    // 待核对锁未解除：Sheet 内再切换也必须是零 POST（不因入口变化绕过原动作）。
    fireEvent.click(within(nextSheet).getByTestId("session-option-toggle-mode-plan"));
    fireEvent.click(within(nextSheet).getByTestId("session-options-apply"));
    await act(async () => {});
    expect(posts).toBe(1);
  });

  it.each(["memory", "stale"] as const)(
    "显式核对读到%s值不得解除未决锁且不新增 POST",
    async (kind) => {
      let gets = 0;
      let posts = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.includes("/session-mode/switch")) {
            posts++;
            throw new TypeError("network down");
          }
          if (url.includes("/session-mode")) {
            gets++;
            const next = twoAxisView();
            // 写入回执丢失后，每一次读取都只给出「记忆值恰等目标」或「非空旧值」；
            // 两者都不是本次写入的证据，显式核对不得据此解锁。
            if (posts > 0) {
              next.groups[0] = {
                ...next.groups[0],
                current: kind === "memory" ? "default" : "plan",
                currentLabel: kind === "memory" ? "操作" : "计划",
                currentSource: kind === "memory" ? "memory" : "screen",
              };
            }
            return json(next);
          }
          throw new Error(`unexpected fetch ${url}`);
        })
      );
      render(<TerminalSessionOptions session={session} />);
      const sheet = await open();
      editAndApply(sheet);
      await waitFor(() =>
        expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled()
      );
      await waitFor(() =>
        expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
      );
      expect(posts).toBe(1);
      fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
      await waitFor(() => expect(gets).toBeGreaterThanOrEqual(4));
      await act(async () => {});
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      await act(async () => {});
      expect(posts).toBe(1);
    }
  );

  it("显式核对读到屏读目标值才解锁：核对本身零 POST", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (url.includes("/session-mode")) {
          // 写入可能已在终端生效但回执丢失：后续所有读取（含 Apply 完成后的
          // 有序刷新）都读到本次目标档；核对必须据此解锁。
          const next = twoAxisView();
          if (posts > 0) {
            next.groups[0] = {
              ...next.groups[0],
              current: "default",
              currentLabel: "操作",
              currentSource: "screen",
            };
          }
          return json(next);
        }
        throw new Error(`unexpected fetch ${url}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await waitFor(() => expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled());
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    expect(posts).toBe(1);
  });

  it("显式核对返回的结构缺少待核对字段时保留锁并禁止后续 POST", async () => {
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          const next = twoAxisView();
          if (gets === 4) next.groups = next.groups.filter((group) => group.id !== "mode");
          return json(next);
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    fireEvent.click(await within(sheet).findByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBe(4));
    await act(async () => {});
    expect.soft(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    const permission = within(sheet).getByTestId("session-option-select-permission");
    fireEvent.change(permission, { target: { value: "readOnly" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await act(async () => {});
    expect.soft(posts).toBe(1);
  });

  it("显式核对 GET 在途时另一写操作开始并结束，旧回读不得解锁", async () => {
    const read = deferred<Response>();
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          return gets === 4 ? read.promise : json(view());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    fireEvent.click(await within(sheet).findByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBe(4));
    act(() => {
      const owner = beginSessionOptionOperation(SID, TERMINAL_MODE_OPERATION_CHANNEL);
      expect(owner).not.toBeNull();
      finishSessionOptionOperation(owner!);
    });
    await act(async () => {
      read.resolve(json(view()));
    });
    expect.soft(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await act(async () => {});
    expect.soft(posts).toBe(1);
  });

  it("写操作仍在途时显式核对不能解除待核对锁或允许后续 POST", async () => {
    const post = deferred<Response>();
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return post.promise;
        }
        if (String(input).includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    act(() => setSessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL, 0, true));
    editAndApply(sheet);
    const recheck = await within(sheet).findByTestId("session-options-recheck");
    let owner: ReturnType<typeof beginSessionOptionOperation> = null;
    act(() => {
      owner = beginSessionOptionOperation(SID, TERMINAL_MODE_OPERATION_CHANNEL);
    });
    expect(owner).not.toBeNull();
    const activePost = fetch("/session-mode/switch", { method: "POST" });
    expect(posts).toBe(1);
    await act(async () => {
      fireEvent.click(recheck);
    });
    expect.soft(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect.soft(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await act(async () => {});
    expect.soft(posts).toBe(1);
    await act(async () => {
      post.resolve(json({ status: "key_sent", verified: true }));
      await activePost;
      finishSessionOptionOperation(owner!);
    });
  });

  it.each([false, true])("双字段最终回读超时保持可核对（第二步 verified=%s）", async (verified) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let gets = 0;
      let posts = 0;
      const staleReadback = deferred<Response>();
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.includes("/session-mode/switch")) {
            posts++;
            // 第一步（mode）已核实；第二步（permission）只受理未核实（accepted）。
            return json({ status: "key_sent", verified: posts === 1 || verified });
          }
          if (url.includes("/session-mode")) {
            gets++;
            // 第 5 次 = 第二步写后的最终回读：挂起不返回（stale/旧载荷稍后才到）。
            if (gets === 5) return staleReadback.promise;
            const next = twoAxisView();
            if (gets >= 4) next.groups[0] = { ...next.groups[0], current: "default" };
            return json(next);
          }
          throw new Error(`unexpected fetch ${url}`);
        })
      );
      render(<TerminalSessionOptions session={session} />);
      const sheet = await open();
      fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
        target: { value: "default" },
      });
      fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
        target: { value: "readOnly" },
      });
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      await waitFor(() => expect(posts).toBe(2));
      await waitFor(() => expect(gets).toBe(5));
      // 第二步回读在途：Sheet 仍在应用、第二步绝不能被旧值提前判成已生效。
      const applyButton = () => within(sheet).getByTestId("session-options-apply");
      expect(applyButton()).toBeDisabled();
      expect(applyButton().textContent).toContain(i18n.t("mobile.sessionOptions.applying"));
      expect(
        within(sheet).queryByTestId("session-options-status")?.textContent ?? ""
      ).not.toContain(i18n.t("mobile.sessionOptions.writeConfirmed"));

      // 未到总时限：仍在应用（证明超时收口来自预算而不是别的路径）。
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      expect(applyButton().textContent).toContain(i18n.t("mobile.sessionOptions.applying"));

      // 总时限到期：没等到回读也必须收口为「可手动核对」，不能停在 applying。
      await act(async () => {
        await vi.advanceTimersByTimeAsync(6_000);
      });
      await waitFor(() => expect(applyButton()).toBeEnabled());
      expect(applyButton().textContent).not.toContain(i18n.t("mobile.sessionOptions.applying"));
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      const recheck = within(sheet).getByTestId("session-options-recheck");
      await waitFor(() => expect(recheck).toBeEnabled());
      // 超时 ≠ 已生效：第二步只能停在「待核对」语义（accepted 或 unknown）。
      const status = within(sheet).getByTestId("session-options-status");
      expect(status).not.toHaveTextContent(i18n.t("mobile.sessionOptions.writeConfirmed"));
      expect(
        status.textContent?.includes(i18n.t("mobile.sessionOptions.writeAccepted")) ||
          status.textContent?.includes(i18n.t("mobile.sessionOptions.writeUnknown"))
      ).toBe(true);

      // 迟到的旧回读（旧载荷）抵达：不得结算第二步、不得解除待核对锁。
      await act(async () => {
        staleReadback.resolve(json(twoAxisView()));
      });
      expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
        i18n.t("mobile.sessionOptions.writeConfirmed")
      );

      // 未重新核对前再次 Apply：零新增 POST（不是「静默解锁」）。
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      await act(async () => {});
      expect(posts).toBe(2);
      expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("双字段首写未验证但步间回读命中时整体显示已生效", async () => {
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: posts !== 1 });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          const next = twoAxisView();
          if (gets >= 4)
            next.groups[0] = { ...next.groups[0], current: "default", currentLabel: "操作" };
          if (gets >= 5)
            next.groups[1] = { ...next.groups[1], current: "readOnly", currentLabel: "只读" };
          return json(next);
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(2));
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("已生效")
    );
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
  });

  it("同实例换配对后旧写结束，当前字段恢复可编辑", async () => {
    const oldPost = deferred<Response>();
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return oldPost.promise;
        }
        if (String(input).includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await waitFor(() => expect(posts).toBe(1));
    expect(within(sheet).getByTestId("session-option-select-mode")).toBeDisabled();
    act(() => {
      advancePairingEpoch();
    });
    await act(async () => {
      oldPost.resolve(json({ status: "key_sent", verified: true }));
    });
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
  });

  it.each(["写前", "步间"] as const)("同实例换配对后旧代%s GET 失败不显示旧提示", async (stage) => {
    const oldRead = deferred<Response>();
    let gets = 0;
    let posts = 0;
    const notices: Array<string | null> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          if (gets === (stage === "写前" ? 3 : 4)) return oldRead.promise;
          return json(stage === "步间" ? twoAxisView() : view());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(
      <TerminalSessionOptions session={session} onNoticeChange={(notice) => notices.push(notice)} />
    );
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    if (stage === "步间")
      fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
        target: { value: "readOnly" },
      });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(stage === "写前" ? 3 : 4));
    expect(posts).toBe(stage === "写前" ? 0 : 1);
    act(() => {
      advancePairingEpoch();
    });
    await act(async () => {
      oldRead.reject(new TypeError("旧配对读取失败"));
    });
    expect.soft(within(sheet).queryByTestId("session-options-status")).toBeNull();
    expect(notices.filter((notice) => notice !== null)).toEqual([]);
  });

  it("未验证写入经目标回读确证后显示已生效并清除待核对提示", async () => {
    let gets = 0;
    const notices: Array<string | null> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch"))
          return json({ status: "key_sent", verified: false });
        if (String(input).includes("/session-mode")) {
          gets++;
          return json(view(gets >= 4 ? "default" : "plan"));
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(
      <TerminalSessionOptions session={session} onNoticeChange={(notice) => notices.push(notice)} />
    );
    const sheet = await open();
    editAndApply(sheet);
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary")).toHaveTextContent("操作")
    );
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
    expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("已生效");
    expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    expect(notices.at(-1) ?? null).toBeNull();
  });
  it("待核对锁更新到 V2 后，持有 V1 的核对不能删除 V2", () => {
    const channel = TERMINAL_MODE_OPERATION_CHANNEL;
    setSessionOptionNeedsRecheck(SID, channel, 0, true);
    const v1 = sessionOptionRecheckRevision(SID, channel);
    expect(v1).toEqual(expect.any(Number));
    setSessionOptionNeedsRecheck(SID, channel, 0, true);
    const v2 = sessionOptionRecheckRevision(SID, channel);
    expect(v2).not.toBe(v1);
    setSessionOptionNeedsRecheck(SID, channel, 0, false, v1);
    expect(sessionOptionNeedsRecheck(SID, channel)).toBe(true);
    expect(sessionOptionRecheckRevision(SID, channel)).toBe(v2);
    setSessionOptionNeedsRecheck(SID, channel, 0, false, v2);
    expect(sessionOptionNeedsRecheck(SID, channel)).toBe(false);
  });

  it.each(["failed", "old"] as const)(
    "未验证回执后最终回读%s，仍挂载时禁止再次 POST",
    async (result) => {
      let gets = 0;
      let posts = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          if (String(input).includes("/session-mode/switch")) {
            posts++;
            return json({ status: "key_sent", verified: false });
          }
          if (String(input).includes("/session-mode")) {
            gets++;
            if (gets === 4 && result === "failed") return new Response("failed", { status: 500 });
            return json(view());
          }
          throw new Error(`unexpected fetch ${String(input)}`);
        })
      );
      render(<TerminalSessionOptions session={session} />);
      const sheet = await open();
      editAndApply(sheet);
      await waitFor(() => expect(gets).toBe(4));
      await within(sheet).findByTestId("session-options-status");
      await waitFor(() => expect(within(sheet).getByTestId("session-options-apply")).toBeEnabled());
      expect.soft(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      await act(async () => {
        fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      });
      expect(posts).toBe(1);
      expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
    }
  );

  it("写后回读等待期间换配对，旧回执不进入 Sheet 或回退新草稿", async () => {
    const readback = deferred<Response>();
    const laterRefresh = deferred<Response>();
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          if (posts === 1) return json({ status: "key_sent", verified: true });
          return new Response(JSON.stringify({ error: "blocked_by_dialog", reason: "旧代拒绝" }), {
            status: 409,
            headers: { "content-type": "application/json" },
          });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          if (gets === 4) {
            const updated = twoAxisView();
            updated.groups[0] = { ...updated.groups[0], current: "default", currentLabel: "操作" };
            return json(updated);
          }
          if (gets === 5) return readback.promise;
          if (gets > 5) return laterRefresh.promise;
          return json(twoAxisView());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(5));
    expect(posts).toBe(2);
    act(() => {
      advancePairingEpoch();
    });
    await act(async () => {
      readback.resolve(json(twoAxisView()));
    });
    expect.soft(within(sheet).queryByTestId("session-options-status")).toBeNull();
    expect(within(sheet).getByTestId("session-option-select-permission")).toHaveValue("readOnly");
  });
  it("未验证的 POST 回执在卸载后到达时仍登记待核对", async () => {
    const post = deferred<Response>();
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return posts === 1 ? post.promise : json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    const first = render(<TerminalSessionOptions session={session} />);
    editAndApply(await open());
    await waitFor(() => expect(posts).toBe(1));
    first.unmount();
    await act(async () => {
      post.resolve(json({ status: "key_sent", verified: false }));
    });
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
  });

  it("步间回读在卸载后显示首步未生效，重挂仍须核对", async () => {
    const between = deferred<Response>();
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          return gets === 4 ? between.promise : json(twoAxisView());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    const first = render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(4));
    expect(posts).toBe(1);
    first.unmount();
    await act(async () => {
      between.resolve(json(twoAxisView()));
    });
    render(<TerminalSessionOptions session={session} />);
    const reopened = await open();
    editAndApply(reopened);
    await within(reopened).findByTestId("session-options-status");
    expect(posts).toBe(1);
    expect(within(reopened).getByTestId("session-options-recheck")).toBeEnabled();
  });

  it("写后回读在旧实例仍挂载时跨配对代际返回，不得更新终端值", async () => {
    const readback = deferred<Response>();
    const laterRefresh = deferred<Response>();
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          if (gets === 4) return readback.promise;
          if (gets > 4) return laterRefresh.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    editAndApply(await open());
    await waitFor(() => expect(gets).toBe(4));
    expect(posts).toBe(1);
    act(() => {
      advancePairingEpoch();
    });
    await act(async () => {
      readback.resolve(json(view("default")));
    });
    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划");
  });
  it("POST 卸载后才网络失败，重挂仍须核对后才能再次发送", async () => {
    const post = deferred<Response>();
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          return posts === 1 ? post.promise : json({ status: "key_sent", verified: true });
        }
        if (String(input).includes("/session-mode")) return json(view());
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    const first = render(<TerminalSessionOptions session={session} />);
    editAndApply(await open());
    await waitFor(() => expect(posts).toBe(1));
    first.unmount();
    await act(async () => {
      post.reject(new TypeError("network down"));
    });
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-status");
    expect(posts).toBe(1);
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
  });

  it("旧核对在新未知写入后返回，不得解除新写入的核对锁", async () => {
    const oldRead = deferred<Response>();
    let gets = 0;
    let posts = 0;
    /** 新实例的显式核对一旦点击，后续读取才返回本次未决目标（default）；此前
     *  mount/open 仍读到屏上旧档 plan，保证草案基线可编辑。 */
    let confirmReads = false;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          if (gets === 4) return oldRead.promise;
          return json(view(confirmReads ? "default" : "plan"));
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    const first = render(<TerminalSessionOptions session={session} />);
    const oldSheet = await open();
    editAndApply(oldSheet);
    fireEvent.click(await within(oldSheet).findByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBe(4));
    const second = render(<TerminalSessionOptions session={session} />);
    fireEvent.click(await within(second.container).findByTestId("session-options-summary"));
    const newSheet = screen.getAllByTestId("session-options-sheet")[1];
    const newRecheck = await within(newSheet).findByTestId("session-options-recheck");
    await waitFor(() => expect(newRecheck).toBeEnabled());
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    confirmReads = true;
    fireEvent.click(within(newSheet).getByTestId("session-options-recheck"));
    await waitFor(() =>
      expect(within(newSheet).queryByTestId("session-options-recheck")).toBeNull()
    );
    await waitFor(() =>
      expect(within(newSheet).getByTestId("session-option-select-mode")).toBeEnabled()
    );
    // 核对已把基线推进到 default：再写另一个目标（plan）产生第二次未知写入。
    fireEvent.change(within(newSheet).getByTestId("session-option-select-mode"), {
      target: { value: "plan" },
    });
    fireEvent.click(within(newSheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(2));
    await within(newSheet).findByTestId("session-options-recheck");
    await act(async () => {
      oldRead.resolve(json(view()));
    });
    first.unmount();
    fireEvent.click(within(newSheet).getByTestId("session-options-apply"));
    await waitFor(() =>
      expect(within(newSheet).getByTestId("session-options-status")).toHaveTextContent("未提交")
    );
    expect(posts).toBe(2);
  });

  it("旧实例仍挂载时换配对，旧代 GET 不得更新当前终端值", async () => {
    const oldRead = deferred<Response>();
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode")) {
          gets++;
          return gets === 2 ? oldRead.promise : json(view());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    await waitFor(() => expect(gets).toBe(2));
    act(() => {
      advancePairingEpoch();
    });
    await act(async () => {
      oldRead.resolve(json(view("default")));
    });
    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划");
  });
  it.each(["unknown", "conflict"] as const)(
    "%s 核对门跨卸载重挂保留，普通打开读取不能放行写入",
    async (kind) => {
      let gets = 0;
      let posts = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.includes("/session-mode/switch")) {
            posts++;
            throw new TypeError("network down");
          }
          if (url.includes("/session-mode")) {
            gets++;
            return json(view(kind === "conflict" && gets === 3 ? "default" : "plan"));
          }
          throw new Error(`unexpected fetch ${url}`);
        })
      );
      const mounted = render(<TerminalSessionOptions session={session} />);
      const first = await open();
      editAndApply(first);
      await within(first).findByTestId("session-options-status");
      if (kind === "unknown") {
        // POST 网络失败 → 可能已写：建未决，卸载重挂仍挡第二入口。
        expect(posts).toBe(1);
        expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
      } else {
        // 写前基线冲突 = 明确零写：不建未决，重挂后允许重新提交。
        expect(posts).toBe(0);
        expect(within(first).getByTestId("session-options-status")).toHaveTextContent("未提交");
        expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false);
      }
      mounted.unmount();
      render(<TerminalSessionOptions session={session} />);
      const second = await open();
      editAndApply(second);
      await within(second).findByTestId("session-options-status");
      // unknown：第二入口被共享未决挡住（仍 1 次 POST）；conflict：零写后重试发出
      // 首次 POST（共 1 次，网络失败 → 进入未决）。
      expect(posts).toBe(1);
      expect(within(second).getByTestId("session-options-recheck")).toBeEnabled();
    }
  );

  it("未知写入后继续编辑，仍可显式重新核对", async () => {
    let posts = 0;
    let gets = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          return json(view());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    await within(sheet).findByTestId("session-options-recheck");
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "plan" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    const recheck = within(sheet).getByTestId("session-options-recheck");
    expect(recheck).toBeEnabled();
    const before = gets;
    fireEvent.click(recheck);
    await waitFor(() => expect(gets).toBeGreaterThan(before));
    expect(posts).toBe(1);
  });

  it("同 sessionId 换配对后旧核对迟到，不得覆盖新配对的终端值", async () => {
    const oldRead = deferred<Response>();
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/session-mode/switch")) {
          posts++;
          throw new TypeError("network down");
        }
        if (String(input).includes("/session-mode")) {
          gets++;
          if (gets === 4) return oldRead.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch ${String(input)}`);
      })
    );
    const old = render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    editAndApply(sheet);
    fireEvent.click(await within(sheet).findByTestId("session-options-recheck"));
    await waitFor(() => expect(gets).toBe(4));
    act(() => {
      advancePairingEpoch();
    });
    old.unmount();
    render(<TerminalSessionOptions session={session} />);
    const current = await open();
    editAndApply(current);
    await within(current).findByTestId("session-options-recheck");
    expect(posts).toBe(2);
    await act(async () => {
      oldRead.resolve(json(view("default")));
    });
    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划");
    fireEvent.click(within(current).getByTestId("session-options-apply"));
    await waitFor(() =>
      expect(within(current).getByTestId("session-options-status")).toHaveTextContent("未提交")
    );
    expect(posts).toBe(2);
  });
});
