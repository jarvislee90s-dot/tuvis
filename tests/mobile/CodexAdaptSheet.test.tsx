// R07（D3）：适配详情的**能力事实同源**与**真实重连展示**。
//
// 验收（集中审查 R07 原文）：
// - 详情消费页面同版 `effectiveOperations`（不是打开时独立 GET 的旧快照）；
// - 独立 GET 只补版本/设置/诊断，且失败时能力表仍可用；
// - 同一完整目标（capabilityIdentity 相同）重连期间沿用上次支持展示并如实标
//   「连接恢复中」；身份变化即清展示缓存（不继承旧目标能力）。
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import CodexAdaptSheet from "@/mobile/CodexAdaptSheet";
import type { SendInfo } from "@/mobile/api";
import type { CodexAdaptDetails, CodexEffectiveOperations } from "@/mobile/codexIpcApi";

const fetchCodexAdaptStatus = vi.fn();
vi.mock("@/mobile/codexIpcApi", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/mobile/codexIpcApi")>();
  return {
    ...actual,
    fetchCodexAdaptStatus: (...args: unknown[]) => fetchCodexAdaptStatus(...args),
    updateCodexAdaptSettings: vi.fn(),
  };
});

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
  fetchCodexAdaptStatus.mockReset();
});

function details(over: Partial<CodexAdaptDetails> = {}): CodexAdaptDetails {
  return {
    sessionId: "s1",
    systemVersion: "macos 27",
    tuvisVersion: "0.6.3",
    desktopBuild: "26.1023.51421",
    autoAdaptEnabled: true,
    hintSeen: true,
    lastFailure: null,
    ...over,
  };
}

function operations(
  allowed: boolean,
  support: CodexEffectiveOperations["operations"][string] extends infer T
    ? T extends { support?: infer S }
      ? S
      : never
    : never = "supported"
): CodexEffectiveOperations {
  return {
    policyRevision: allowed ? 7 : 8,
    capabilityIdentity: "cap-id-1",
    operations: {
      async_answer_idle: {
        implemented: true,
        allowed,
        requiresAutoAdapt: true,
        evidence: "contract_matched",
        support,
        reasonCode: allowed ? null : "operation_auto_adapt_off",
      },
    },
  };
}

describe("R07 详情能力事实同源", () => {
  it("r07_detail_renders_page_scope_operations_not_its_own_get", async () => {
    // 独立 GET 给出**旧**快照（allowed=true）；页面同版是 allowed=false。
    fetchCodexAdaptStatus.mockResolvedValue(
      details({
        effectiveOperations: operations(true),
        autoAdaptEnabled: false,
      })
    );
    render(
      <CodexAdaptSheet
        sessionId="s1"
        open
        onClose={() => undefined}
        effectiveOperations={operations(false)}
      />
    );
    // 版本/设置/诊断来自独立 GET（辅助面）。
    expect(await screen.findByTestId("codex-adapt-system")).toHaveTextContent("macos 27");
    expect(screen.getByTestId("codex-adapt-toggle")).toHaveAttribute("aria-checked", "false");
    // 能力表来自**页面同版**，不是 GET 的旧快照。
    const row = screen.getByTestId("codex-adapt-op-async_answer_idle");
    expect(row).toHaveAttribute("data-allowed", "false");
    expect(row).toHaveTextContent("适配已关闭");
  });

  it("r07_detail_follows_page_operations_when_they_change_after_open", async () => {
    fetchCodexAdaptStatus.mockResolvedValue(details({ effectiveOperations: operations(true) }));
    const { rerender } = render(
      <CodexAdaptSheet
        sessionId="s1"
        open
        onClose={() => undefined}
        effectiveOperations={operations(true, "supported")}
      />
    );
    await screen.findByTestId("codex-adapt-system");
    expect(screen.getByTestId("codex-adapt-op-async_answer_idle")).toHaveAttribute(
      "data-allowed",
      "true"
    );

    // 页面换了一版：allowed 翻转 + support 变为识别中（新目标/未识别）。
    rerender(
      <CodexAdaptSheet
        sessionId="s1"
        open
        onClose={() => undefined}
        effectiveOperations={operations(false, "identifying")}
      />
    );
    const row = screen.getByTestId("codex-adapt-op-async_answer_idle");
    expect(row).toHaveAttribute("data-allowed", "false");
    expect(row).toHaveAttribute("data-support", "identifying");
    expect(row).toHaveTextContent("识别中");
  });

  it("r07_detail_operations_survive_independent_get_failure", async () => {
    fetchCodexAdaptStatus.mockRejectedValue(new Error("network down"));
    render(
      <CodexAdaptSheet
        sessionId="s1"
        open
        onClose={() => undefined}
        effectiveOperations={operations(true)}
      />
    );
    // 独立 GET 失败只影响辅助面（版本/设置/诊断 + 错误提示）。
    expect(await screen.findByRole("alert")).toHaveTextContent("读取适配状态失败");
    // 能力表照常可用（页面同版事实不依赖独立 GET）。
    expect(screen.getByTestId("codex-adapt-op-async_answer_idle")).toHaveAttribute(
      "data-allowed",
      "true"
    );
  });

  it("r07_missing_page_operations_does_not_fall_back_to_stale_get", async () => {
    // 页面还没给出能力事实（旧载荷/未知）：详情不得改用独立 GET 的旧快照冒充。
    fetchCodexAdaptStatus.mockResolvedValue(details({ effectiveOperations: operations(true) }));
    render(<CodexAdaptSheet sessionId="s1" open onClose={() => undefined} />);
    await screen.findByTestId("codex-adapt-system");
    expect(screen.queryByTestId("codex-adapt-op-async_answer_idle")).toBeNull();
  });
});

/**
 * Windows UIA 候选：适配详情是**唯一**呈现整条会话 send-info 申报面的地方
 * （SessionDetail 只把 route=desktop_uia 的 send-info 透传进来）。
 *
 * 纪律：理由必须同源展示——`data-reason` 带原始 reasonCode，正文给人话。
 * 尤其 `uia_thread_state_unknown`（读不出桌面线程空闲/无待处理）不能退化为
 * 裸机器码或笼统「不可用」，否则用户无法判断为什么 Windows 直写没走。
 */
describe("Windows UIA 通道：适配详情展示 reason", () => {
  beforeEach(() => {
    fetchCodexAdaptStatus.mockResolvedValue(details());
  });

  function renderWithUia(info: SendInfo) {
    return render(
      <CodexAdaptSheet sessionId="s1" open onClose={() => undefined} uiaSendInfo={info} />
    );
  }

  it("uia_reason_thread_state_unknown：原始 reason 上 data-reason，正文给可读中文", async () => {
    renderWithUia({
      injectable: false,
      route: "desktop_uia",
      reasonCode: "uia_thread_state_unknown",
    } as SendInfo);
    const note = await screen.findByTestId("codex-adapt-uia-send");
    expect(note.getAttribute("data-reason")).toBe("uia_thread_state_unknown");
    expect(note.textContent).toContain("Windows UIA 静态资格");
    // 不能是裸机器码，也不能笼统「不可用」——Thread 状态读不出是可诊断的具体面。
    expect(note.textContent).toContain("无法确认桌面线程空闲且没有待处理请求");
    expect(note.textContent).not.toContain("uia_thread_state_unknown");
  });

  it("uia_reason_draft_present：展示原始原因码及可读的桌面草稿提示", async () => {
    renderWithUia({
      injectable: false,
      route: "desktop_uia",
      reasonCode: "uia_draft_present",
    } as SendInfo);
    const note = await screen.findByTestId("codex-adapt-uia-send");
    expect(note.getAttribute("data-reason")).toBe("uia_draft_present");
    expect(note.textContent).toContain("Windows UIA");
    expect(note.textContent).toContain("桌面输入框已有草稿");
    expect(screen.queryByTestId("codex-adapt-ax-send")).toBeNull();
  });

  it("uia_injectable：可注入时显示可用，不带拒绝 reason", async () => {
    renderWithUia({
      injectable: true,
      route: "desktop_uia",
      actionId: "synthetic-action",
      actionTicket: "synthetic-ticket",
      pairingScope: "synthetic-pairing",
      hostId: "synthetic-host",
    } as SendInfo);
    const note = await screen.findByTestId("codex-adapt-uia-send");
    expect(note.getAttribute("data-reason")).toBeNull();
    expect(note.textContent).toContain("可尝试发送纯文本");
    expect(note.textContent).toContain("仍需");
    expect(screen.getByTestId("codex-adapt-uia-foreground-hint")).toBeTruthy();
  });

  it("不可注入时不显示置前提示", async () => {
    renderWithUia({ injectable: false, route: "desktop_uia" } as SendInfo);
    await screen.findByTestId("codex-adapt-uia-send");
    expect(screen.queryByTestId("codex-adapt-uia-foreground-hint")).toBeNull();
  });

  it("uia_absent：未申报 UIA 通道时详情不渲染 UIA 行（零误报）", async () => {
    render(<CodexAdaptSheet sessionId="s1" open onClose={() => undefined} />);
    await screen.findByTestId("codex-adapt-system");
    expect(screen.queryByTestId("codex-adapt-uia-send")).toBeNull();
  });
});
