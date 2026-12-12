// C08 / I5：一次 Apply 的整批结算。
//
// 本文件按“先红后绿”写：下面的反例在旧实现上必须红——
// - 终态 GET 断网（非 timeout 的 fetch reject）被吞，字段仍报 confirmed；
// - 终态 GET 返回非空但仍是旧值（非空错配）仍报 confirmed；
// - 终态 GET 来自旧代际（配对代际已变）仍被当作有效回执；
// - 切会话中途收到旧会话的读回后不得再发后续 POST。
//
// 纪律：只有 confirmed 才能显示「已生效」；accepted/unknown 都保留待核对入口。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { TerminalSessionOptions } from "@/mobile/SessionOptions";
import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import {
  TERMINAL_MODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  isSessionOptionOperationBusy,
  resetSessionOptionOperationsForTests,
  sessionOptionNeedsRecheck,
  settleField,
} from "@/mobile/session-option-operations";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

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

const SID = "session_0000000000000000000000000000000a";
const SID_2 = "session_0000000000000000000000000000000b";
const session = { id: SID, pid: 1711, agentType: "codex", title: "结算测试" };
const session2 = { id: SID_2, pid: 1712, agentType: "codex", title: "另一个会话" };

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

function view(
  opts: {
    modeCurrent?: "plan" | "default";
    permissionCurrent?: string;
    modeSource?: "screen" | "memory" | "null";
  } = {}
) {
  const modeCurrent = opts.modeCurrent ?? "plan";
  const permissionCurrent = opts.permissionCurrent ?? "default";
  return {
    tool: "codex",
    current: modeCurrent,
    currentLabel: modeCurrent === "plan" ? "计划" : "操作",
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
        current: modeCurrent,
        currentLabel: modeCurrent === "plan" ? "计划" : "操作",
        currentSource: opts.modeSource ?? "screen",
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
        currentLabel: permissionCurrent === "readOnly" ? "只读" : "默认",
        currentSource: "screen",
        tiers: [
          { mode: "readOnly", label: "只读", selectable: true },
          { mode: "default", label: "默认", selectable: true },
          { mode: "acceptEdits", label: "自动审批", selectable: true },
        ],
        legacy: [],
      },
    ],
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function open() {
  fireEvent.click(await screen.findByTestId("session-options-summary"));
  const sheet = await screen.findByTestId("session-options-sheet");
  await waitFor(() =>
    expect(within(sheet).getByTestId("session-option-select-mode")).toBeEnabled()
  );
  return sheet;
}

function fieldState(sheet: HTMLElement, key: string): string | null {
  return (
    sheet
      .querySelector(`[data-option-key="${key}"] [data-field-state]`)
      ?.getAttribute("data-field-state") ?? null
  );
}

describe("C08 Apply 整批结算：终态回读是唯一确认依据", () => {
  it("终态 GET 断网（非 timeout）→ 提交过的字段全部 unknown，不显示已生效", async () => {
    const finalRead = deferred<Response>();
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
          // #1 挂载、#2 打开面板、#3 写前现读、#4 终态回读（断网）
          if (gets === 4) return finalRead.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(4));
    expect(posts).toBe(1);
    await act(async () => {
      finalRead.reject(new TypeError("network down"));
    });

    await within(sheet).findByTestId("session-options-status");
    expect(fieldState(sheet, "mode")).toBe("unknown");
    expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeUnknown")
    );
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
    // preserveDraft：草稿仍保留用户选择，不伪装成已生效后回退。
    expect(
      (within(sheet).getByTestId("session-option-select-mode") as HTMLSelectElement).value
    ).toBe("default");
    // 结果未知未核对前再次 Apply：零新增 POST。
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await act(async () => {});
    expect(posts).toBe(1);
  });

  it("终态 GET 返回非空但仍是旧值 → unknown，不显示已生效", async () => {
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
          // 终态回读读到的是**非空旧值**（宿主仍是 plan）——不是“未读到”。
          return json(view({ modeCurrent: "plan" }));
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(1));
    await within(sheet).findByTestId("session-options-status");
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(4));

    expect(fieldState(sheet, "mode")).toBe("unknown");
    expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeUnknown")
    );
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
  });

  it("终态 GET 的读票已过期（同会话更新的写代际顶掉本次回读）→ unknown，而不是 confirmed", async () => {
    // “旧代际响应”在同一会话/通道上的生产形态：本次 Apply 的终态回读在途时，
    // 写代际前进（另一入口完成写入/revision 前进），本次 ticket 的 revision 过期。
    // 该读即使返回“目标值”也不得成为本次 Apply 的有效回执（settleField 的
    // generation 不匹配分支另有单测覆盖）。
    const finalRead = deferred<Response>();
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
          if (gets === 4) return finalRead.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(4));
    expect(posts).toBe(1);
    // 写代际前进：旧写 owner 的读票不再属于当前 revision。
    act(() => {
      resetSessionOptionOperationsForTests();
    });
    // 过期代际的读即使返回“目标值”，也不能成为本次 Apply 的有效回执。
    await act(async () => {
      finalRead.resolve(json(view({ modeCurrent: "default" })));
    });

    await within(sheet).findByTestId("session-options-status");
    expect(fieldState(sheet, "mode")).toBe("unknown");
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
  });

  it("切会话中途：旧会话的读回不得触发后续 POST，新会话也不显示旧回执", async () => {
    const switchRead = deferred<Response>();
    let gets = 0;
    const posts: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          const body = JSON.parse(String(init?.body ?? "{}")) as { group?: string };
          posts.push(body.group ?? "");
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          const parsed = new URL(url, "http://localhost");
          if (parsed.searchParams.get("session_id") === SID_2) {
            // 新会话的 GET 永远返回它自己的稳定视图。
            return json(view());
          }
          gets += 1;
          // 旧会话的步间回读：挂起，切会话后才返回“第一步已生效”。
          if (gets === 4) return switchRead.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    const mounted = render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-permission"), {
      target: { value: "readOnly" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(gets).toBe(4));
    expect(posts).toEqual(["mode"]);

    mounted.rerender(<TerminalSessionOptions session={session2} />);
    await act(async () => {
      switchRead.resolve(json(view({ modeCurrent: "default" })));
    });
    await act(async () => {});
    // 切会话后旧会话不得继续发第二个 POST。
    expect(posts).toEqual(["mode"]);

    // 新会话的 Sheet 可正常打开，且不显示旧会话的 confirmed/unknown 回执。
    const newSheet = await open();
    expect(within(newSheet).queryByTestId("session-options-status")).toBeNull();
    expect(fieldState(newSheet, "mode")).toBeNull();
  });

  it("终态回读读不到该字段（无读能力）→ 最多 accepted，不得 confirmed", async () => {
    let gets = 0;
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts += 1;
          return json({ status: "key_sent", verified: false });
        }
        if (url.includes("/session-mode")) {
          gets += 1;
          if (gets >= 4) {
            // 终态读成功，但该字段 current 缺失（读能力不可用）。
            return json({
              ...view(),
              groups: view().groups.filter((group) => group.id !== "mode"),
            });
          }
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(1));
    await within(sheet).findByTestId("session-options-status");

    // 排队/受理状态未知 → 待核对；不得显示已生效。
    expect(fieldState(sheet, "mode")).not.toBe("confirmed");
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
  });

  it("独立已读证实的字段保住证据：同批另一字段终态断网不清洗已确认字段", async () => {
    const finalRead = deferred<Response>();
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
          // #1 挂载、#2 打开面板、#3 写前现读、#4 步间回读（mode 已生效）、
          // #5 终态回读（断网）。
          if (gets === 4) return json(view({ modeCurrent: "default" }));
          if (gets === 5) return finalRead.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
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
    await act(async () => {
      finalRead.reject(new TypeError("network down"));
    });

    await within(sheet).findByTestId("session-options-status");
    // 第一步经步间回读证实 → confirmed；第二步只有写后终态读，终态断网 → unknown。
    expect(fieldState(sheet, "mode")).toBe("confirmed");
    expect(fieldState(sheet, "permission")).toBe("unknown");
    // 待核对入口保留、终态与 POST 次数同时成立。
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
    expect(within(sheet).getByTestId("session-options-apply")).toBeEnabled();
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
    expect(posts).toBe(2);
  });

  it("终端配置读写携带冻结身份：host/tool/session/pid 逐请求一致", async () => {
    rememberConfirmedHostId("host-A");
    const seen: string[] = [];
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts += 1;
          seen.push(`POST ${url} ${String(init?.body ?? "")}`);
          return json({ status: "key_sent", verified: true });
        }
        if (url.includes("/session-mode")) {
          seen.push(`GET ${url}`);
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={{ ...session, pid: 4242 }} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(1));

    const getUrls = seen.filter((entry) => entry.startsWith("GET "));
    expect(getUrls.length).toBeGreaterThanOrEqual(4);
    for (const entry of getUrls) {
      const parsed = new URL(entry.slice(4), "http://localhost");
      expect(parsed.searchParams.get("session_id")).toBe(SID);
      expect(parsed.searchParams.get("agent_type")).toBe("codex");
      expect(parsed.searchParams.get("expected_host_id")).toBe("host-A");
      expect(parsed.searchParams.get("expected_pid")).toBe("4242");
    }
    const post = seen.find((entry) => entry.startsWith("POST "));
    expect(post).toBeDefined();
    expect(JSON.parse(post!.slice(post!.indexOf("{")).trim())).toMatchObject({
      sessionId: SID,
      target: "default",
      group: "mode",
      agentType: "codex",
      expectedHostId: "host-A",
      expectedPid: 4242,
    });
  });

  it("记忆值恰等目标：只是上次状态，不得确认也不得清锁", async () => {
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
          // 写前基线仍是屏读的旧档（允许本次写）；第一个 POST 之后的所有读取
          // 只剩「上次切换」记忆，且记忆值恰好等于目标——它不是本次写入的证据。
          if (posts > 0) return json(view({ modeCurrent: "default", modeSource: "memory" }));
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(posts).toBe(1));
    await within(sheet).findByTestId("session-options-status");
    await waitFor(() => expect(gets).toBeGreaterThanOrEqual(4));

    expect(fieldState(sheet, "mode")).not.toBe("confirmed");
    expect(fieldState(sheet, "mode")).toBe("accepted");
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
    expect(sessionOptionNeedsRecheck(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
    expect(posts).toBe(1);
  });

  it("首写后切目标（同 SID 换工具）：不再发第二个 POST", async () => {
    const stepRead = deferred<Response>();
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
          if (gets === 4) return stepRead.promise;
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    const mounted = render(<TerminalSessionOptions session={session} />);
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

    // 同 SID 但会话工具已切到另一家：旧 Apply 的冻结身份失效，步间读回也不得
    // 触发第二个 POST。
    mounted.rerender(<TerminalSessionOptions session={{ ...session, agentType: "claude" }} />);
    await act(async () => {
      stepRead.resolve(json(view({ modeCurrent: "default" })));
    });
    await act(async () => {});
    expect(posts).toBe(1);
  });

  it("整批单 owner：竞争入口在批中（含队列外 ready GET 落地）仍不能取得写权", async () => {
    const stepRead = deferred<Response>();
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
          // #4 = 第一步后的步间回读：挂起，期间插入另一入口的 Apply 尝试。
          if (gets === 4) return stepRead.promise;
          if (gets >= 5)
            return json(view({ modeCurrent: "default", permissionCurrent: "readOnly" }));
          return json(view());
        }
        throw new Error(`unexpected fetch: ${url}`);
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
    await waitFor(() => expect(gets).toBe(4));
    expect(posts).toBe(1);
    // 批中：同一会话/通道的第二入口取不到 owner（生产 Apply 自己持有，不是测试
    // 直接造的 owner）。一次普通 GET 已经落地（#3 写前现读），仍未释放整批。
    expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(true);
    expect(beginSessionOptionOperation(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBeNull();

    await act(async () => {
      stepRead.resolve(json(view({ modeCurrent: "default" })));
    });
    await waitFor(() => expect(posts).toBe(2));
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
  });

  it("纯核对（重新核对/打开面板）新增 POST 恒为零", async () => {
    let posts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-mode/switch")) {
          posts += 1;
          throw new TypeError("network down");
        }
        if (url.includes("/session-mode")) {
          // 写入可能已在终端生效但回执丢失：核对读到的正是本次未决目标。
          return json(posts > 0 ? view({ modeCurrent: "default" }) : view());
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );

    render(<TerminalSessionOptions session={session} />);
    const sheet = await open();
    fireEvent.change(within(sheet).getByTestId("session-option-select-mode"), {
      target: { value: "default" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() => expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled());
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, TERMINAL_MODE_OPERATION_CHANNEL)).toBe(false)
    );
    expect(posts).toBe(1);

    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull());
    expect(posts).toBe(1);
    fireEvent.click(within(sheet).getByTestId("session-options-cancel"));
    fireEvent.click(await screen.findByTestId("session-options-summary"));
    await screen.findByTestId("session-options-sheet");
    expect(posts).toBe(1);
  });
});

describe("settleField 结算原语", () => {
  const target = { sessionId: SID, generation: 7, pairingEpoch: 3 };

  it("原目标/代际/配对代际全部一致且有匹配回读 → confirmed", () => {
    expect(
      settleField(target, target, "default", {
        status: "key_sent",
        verified: true,
        observed: "default",
      })
    ).toBe("confirmed");
  });

  it("非空回读与提交值不一致（返回的正是旧值）→ unknown", () => {
    expect(
      settleField(target, target, "default", {
        status: "key_sent",
        verified: true,
        observed: "plan",
      })
    ).toBe("unknown");
  });

  it.each([
    ["会话", { ...target, sessionId: SID_2 }],
    ["代际", { ...target, generation: 8 }],
    ["配对代际", { ...target, pairingEpoch: 4 }],
  ])("原目标%s不一致 → unknown，即使回读命中", (_label, stale) => {
    expect(
      settleField(target, stale, "default", {
        status: "key_sent",
        verified: true,
        observed: "default",
      })
    ).toBe("unknown");
  });

  it("终态目标缺失（切会话/已卸载）→ unknown", () => {
    expect(
      settleField(target, null, "default", {
        status: "key_sent",
        verified: true,
        observed: "default",
      })
    ).toBe("unknown");
  });

  it("没有回执 → unknown；明确拒绝 → failed；无回读时 verified 回执最多 confirmed/否则 accepted", () => {
    expect(settleField(target, target, "default", { status: "none" })).toBe("unknown");
    expect(settleField(target, target, "default", { status: "failed" })).toBe("failed");
    expect(settleField(target, target, "default", { status: "key_sent", verified: true })).toBe(
      "confirmed"
    );
    expect(settleField(target, target, "default", { status: "key_sent", verified: false })).toBe(
      "accepted"
    );
    // 回读成功但无该字段/无读能力（null）→ 最多 accepted。
    expect(
      settleField(target, target, "default", {
        status: "key_sent",
        verified: true,
        observed: null,
      })
    ).toBe("accepted");
  });
});
