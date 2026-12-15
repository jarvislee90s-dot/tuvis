// Task 12 · 页面编排：A/B 固定展开、C 默认展开、E 默认收起；切范围/页签折叠状态保留；
// B 局部筛选不影响全局 hero；C 分组切换不影响 B。
//
// 2026-12-09 Task 4 迁移：B 不再是「全部/按工具/按渠道」的单序列筛选，而是四维分组趋势
// （`useUsageGroupedTrendQuery`，默认按模型 + 堆积）。原 usage_trend/usage_channel_options
// 相关的用例改写为分组趋势契约：切维度只换该卡查询、模式/展开不换查询、旧渠道选项不再请求。
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";

window.matchMedia = ((query: string) => ({
  matches: false,
  media: query,
  onchange: null,
  addListener: vi.fn(),
  removeListener: vi.fn(),
  addEventListener: vi.fn(),
  removeEventListener: vi.fn(),
  dispatchEvent: vi.fn(),
})) as unknown as typeof window.matchMedia;

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    isMaximized: vi.fn(async () => false),
    onResized: vi.fn(async () => () => {}),
    minimize: vi.fn(),
    toggleMaximize: vi.fn(),
    close: vi.fn(),
  }),
}));

import i18n from "@/i18n";
import { UsageDashboardBody } from "@/components/usage/UsageDashboardBody";
import { tauriInvokeMock } from "../msw/tauriMocks";

type InvokeCall = [string, Record<string, unknown> | undefined];

function callsOf(cmd: string): InvokeCall[] {
  return tauriInvokeMock.mock.calls.filter(([c]) => c === cmd) as InvokeCall[];
}

type Impl = (cmd: string, args?: unknown) => Promise<unknown>;

/** 在既有 mock 路由上覆写指定命令；返回恢复函数 */
function override(overrides: Record<string, Impl>) {
  const original = tauriInvokeMock.getMockImplementation() as
    ((cmd: string, args?: unknown) => Promise<unknown>) | undefined;
  tauriInvokeMock.mockImplementation((cmd: string, args?: unknown) =>
    overrides[cmd] ? overrides[cmd](cmd, args) : (original?.(cmd, args) ?? Promise.resolve())
  );
  return () => {
    if (original) tauriInvokeMock.mockImplementation(original);
  };
}

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  return render(<UsageDashboardBody active />, { wrapper });
}

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

beforeEach(() => {
  localStorage.clear();
});

describe("usage-dashboard V2 编排", () => {
  it("T2-1. 默认全部：五维顺序、蓝线/圆点/淡填充/Y 轴、两模式禁用，查询映射模型", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-trend-svg")).toBeTruthy());

    // 只有一条模型查询（total 映射 model）：无第五维 IPC、无旧单线接口调用。
    expect(callsOf("usage_grouped_trend")).toHaveLength(1);
    expect(callsOf("usage_grouped_trend")[0][1]).toEqual({
      range: { preset: "last7d" },
      groupBy: "model",
    });
    expect(callsOf("usage_trend")).toHaveLength(0);

    const order = ["model", "tool", "billingProfile", "project", "total"];
    const buttons = order.map((dim) => screen.getByTestId(`usage-trend-group-${dim}`));
    for (let i = 1; i < buttons.length; i += 1) {
      expect(buttons[i - 1].compareDocumentPosition(buttons[i])).toBe(
        Node.DOCUMENT_POSITION_FOLLOWING
      );
    }
    expect(buttons[4]).toHaveAttribute("aria-pressed", "true");
    for (const mode of ["separate", "stacked"]) {
      expect(screen.getByTestId(`usage-trend-mode-${mode}`)).toBeDisabled();
      expect(screen.getByTestId(`usage-trend-mode-${mode}`)).toHaveAttribute(
        "aria-pressed",
        "false"
      );
    }

    expect(screen.getAllByTestId("usage-trend-line")).toHaveLength(1);
    expect(screen.getAllByTestId("usage-trend-dot").length).toBeGreaterThan(0);
    expect(screen.getByTestId("usage-trend-area").getAttribute("fill")).toMatch(/^url\(/);
    expect(screen.getAllByTestId("usage-trend-grid").length).toBeGreaterThan(0);
    expect(screen.queryByTestId("usage-trend-bar")).toBeNull();
    expect(screen.getByTestId("usage-trend-summary")).toHaveTextContent("峰值");
    expect(screen.getByTestId("usage-trend-summary")).toHaveTextContent("区间合计");
    expect(screen.getByTestId("usage-trend-axis-note")).toHaveTextContent(
      i18n.t("usage.trend.descTotal")
    );

    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(
      screen.getByTestId("usage-trend-tooltip").querySelectorAll("[data-series]")
    ).toHaveLength(0);
  });

  it("T2-2. 切维度清提示；模式/展开记忆、不重查；全部与模型共用同一查询缓存", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-trend-svg")).toBeTruthy());
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    const calls = callsOf("usage_grouped_trend").length;
    const stats = screen.getByTestId("usage-trend-total").textContent;

    fireEvent.click(screen.getByTestId("usage-trend-group-model"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-trend-group-model")).toHaveAttribute("aria-pressed", "true")
    );
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    // 共享缓存：全部→模型只带出已缓存的 model 响应，没有第二次 IPC。
    expect(callsOf("usage_grouped_trend")).toHaveLength(calls);
    expect(screen.getAllByTestId("usage-trend-bar").length).toBeGreaterThan(0);
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(stats);

    fireEvent.click(screen.getByTestId("usage-trend-mode-separate"));
    expect(screen.getByTestId("usage-trend-mode-separate")).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByTestId("usage-trend-expand"));
    expect(screen.getByTestId("usage-trend-expand")).toHaveAttribute("aria-expanded", "true");
    expect(callsOf("usage_grouped_trend")).toHaveLength(calls);

    fireEvent.click(screen.getByTestId("usage-trend-group-total"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "true")
    );
    // 回到全部：模式与展开状态保留但真正禁用；摘要不随折叠变、不重查。
    expect(screen.getAllByTestId("usage-trend-line")).toHaveLength(1);
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(stats);
    expect(callsOf("usage_grouped_trend")).toHaveLength(calls);
    expect(screen.getByTestId("usage-trend-mode-separate")).toBeDisabled();
    expect(screen.getByTestId("usage-trend-mode-separate")).toHaveAttribute(
      "aria-pressed",
      "false"
    );
  });

  it("T2-3. 其它卡/全局范围独立；加载、空态、错误不造历史线", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    const distCalls = callsOf("usage_distribution").length;
    fireEvent.click(screen.getByTestId("usage-dist-group-model"));
    await waitFor(() => expect(callsOf("usage_distribution").length).toBeGreaterThan(distCalls));
    expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-hero")).toHaveTextContent("203.70万");
    cleanup();

    localStorage.setItem("mam-mock-usage", "empty");
    renderPage();
    const trendCard = await screen.findByTestId("usage-trend-card");
    await waitFor(() => expect(within(trendCard).getByTestId("usage-trend-empty")).toBeTruthy());
    expect(within(trendCard).queryByTestId("usage-trend-svg")).toBeNull();
    expect(within(trendCard).queryByTestId("usage-trend-line")).toBeNull();
    expect(within(trendCard).queryByTestId("usage-trend-peak")).toBeNull();
    cleanup();

    localStorage.clear();
    const restore = override({
      usage_grouped_trend: () => Promise.reject({ code: "usage-db-failed", detail: "trend boom" }),
    });
    renderPage();
    expect(await screen.findByTestId("usage-trend-error")).toHaveTextContent("trend boom");
    expect(screen.queryByTestId("usage-trend-line")).toBeNull();
    restore();
  });

  it("1. A/B 无折叠钮；C 初始展开；E 收起且卡头摘要常在", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");

    // A Token 总览与 B 用量趋势固定展开：卡壳里没有折叠按钮
    // （B 卡内允许 Top5 展开按钮，但它不是卡片折叠钮）
    expect(screen.getByTestId("usage-summary-card").querySelector("[aria-expanded]")).toBeNull();
    expect(
      screen.getByTestId("usage-trend-card").querySelector('[data-testid^="usage-fold-toggle"]')
    ).toBeNull();
    // B 默认「全部」单线（查询映射模型）；模式按钮禁用且均不选中
    expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-trend-mode-stacked")).toHaveAttribute("aria-pressed", "false");

    // C 默认 billingProfile 且展开
    expect(screen.getByTestId("usage-fold-toggle-distribution")).toHaveAttribute(
      "aria-expanded",
      "true"
    );
    // 折叠指示符是 Chevron 图标（展开向下 / 收起向右），不再是 +/− 文本
    expect(
      screen.getByTestId("usage-fold-toggle-distribution").querySelector("svg.lucide-chevron-down")
    ).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId("usage-fold-content-distribution")).toBeTruthy());
    expect(
      callsOf("usage_distribution").some(
        (c) =>
          JSON.stringify(c[1]) ===
          JSON.stringify({
            range: { preset: "last7d" },
            groupBy: "billingProfile",
          })
      )
    ).toBe(true);

    // E 默认收起；卡头摘要在空态/收起时仍可见
    expect(screen.getByTestId("usage-fold-toggle-work")).toHaveAttribute("aria-expanded", "false");
    expect(
      screen.getByTestId("usage-fold-toggle-work").querySelector("svg.lucide-chevron-right")
    ).toBeTruthy();
    expect(screen.queryByTestId("usage-fold-content-work")).toBeNull();
    expect(screen.getByTestId("usage-fold-summary-work")).toBeTruthy();

    // 展开 E 显示原内容（无卡中卡 body）
    fireEvent.click(screen.getByTestId("usage-fold-toggle-work"));
    expect(screen.getByTestId("usage-fold-toggle-work")).toHaveAttribute("aria-expanded", "true");
    expect(
      screen.getByTestId("usage-fold-toggle-work").querySelector("svg.lucide-chevron-down")
    ).toBeTruthy();
    expect(screen.getByTestId("usage-work-body")).toBeTruthy();
  });

  it("2. 切范围 / 切页签后折叠状态保留（不在 board 条件子树里重置）", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");

    // 收起 C、展开 E 作为初始基线（D 默认展开，见用例 10）
    fireEvent.click(screen.getByTestId("usage-fold-toggle-distribution"));
    fireEvent.click(screen.getByTestId("usage-fold-toggle-work"));
    expect(screen.getByTestId("usage-fold-toggle-distribution")).toHaveAttribute(
      "aria-expanded",
      "false"
    );
    expect(screen.getByTestId("usage-fold-toggle-work")).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByTestId("usage-fold-toggle-cost")).toHaveAttribute("aria-expanded", "true");

    // 切范围
    fireEvent.click(screen.getByText("近 30 天"));
    await waitFor(() =>
      expect(screen.getByText("近 30 天")).toHaveAttribute("aria-pressed", "true")
    );
    expect(screen.getByTestId("usage-fold-toggle-distribution")).toHaveAttribute(
      "aria-expanded",
      "false"
    );
    expect(screen.getByTestId("usage-fold-toggle-work")).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByTestId("usage-fold-toggle-cost")).toHaveAttribute("aria-expanded", "true");

    // 切到记录页再回看板
    fireEvent.click(screen.getByTestId("usage-tab-records"));
    fireEvent.click(screen.getByTestId("usage-tab-board"));
    await screen.findByTestId("usage-hero");
    expect(screen.getByTestId("usage-fold-toggle-distribution")).toHaveAttribute(
      "aria-expanded",
      "false"
    );
    expect(screen.getByTestId("usage-fold-toggle-work")).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByTestId("usage-fold-toggle-cost")).toHaveAttribute("aria-expanded", "true");
  });

  it("3. B 使用分组趋势：默认按模型区间 7 天；不再请求旧单序列趋势与渠道选项", async () => {
    renderPage();
    const hero = await screen.findByTestId("usage-hero");
    expect(hero).toHaveTextContent("203.70万");

    await waitFor(() =>
      expect(
        callsOf("usage_grouped_trend").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({ range: { preset: "last7d" }, groupBy: "model" })
        )
      ).toBe(true)
    );
    // 旧单序列接口与渠道选项不再由看板发起（接口保留不删）
    expect(callsOf("usage_trend")).toHaveLength(0);
    expect(callsOf("usage_channel_options")).toHaveLength(0);
    // A 的 hero 与 B 的区间合计互不串台
    expect(screen.getByTestId("usage-hero")).toHaveTextContent("203.70万");
    await waitFor(() => expect(screen.getByTestId("usage-trend-total")).toBeTruthy());
  });

  it("4. 分布切换只改 C 查询，不改变 B 的趋势选择", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-dist-group-model")).toBeTruthy());
    const trendCallsBefore = callsOf("usage_grouped_trend").length;

    fireEvent.click(screen.getByTestId("usage-dist-group-model"));
    await waitFor(() =>
      expect(
        callsOf("usage_distribution").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({
              range: { preset: "last7d" },
              groupBy: "model",
            })
        )
      ).toBe(true)
    );

    expect(callsOf("usage_grouped_trend").length).toBe(trendCallsBefore);
    for (const call of callsOf("usage_grouped_trend")) {
      expect(call[1]?.groupBy).toBe("model");
    }
  });

  it("5. 分布维度 / 趋势维度切范围与页签后保留", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");

    fireEvent.click(screen.getByTestId("usage-trend-group-tool"));
    fireEvent.click(screen.getByTestId("usage-dist-group-model"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-dist-group-model")).toHaveAttribute("aria-pressed", "true")
    );
    expect(screen.getByTestId("usage-trend-group-tool")).toHaveAttribute("aria-pressed", "true");

    // 切范围：两个状态都保留，并用同一 groupBy 重查
    fireEvent.click(screen.getByText("近 30 天"));
    await waitFor(() =>
      expect(
        callsOf("usage_grouped_trend").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({ range: { preset: "last30d" }, groupBy: "tool" })
        )
      ).toBe(true)
    );
    await waitFor(() => expect(screen.getByTestId("usage-dist-group-model")).toBeTruthy());
    expect(screen.getByTestId("usage-dist-group-model")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-trend-group-tool")).toHaveAttribute("aria-pressed", "true");

    // 切页签再回来
    fireEvent.click(screen.getByTestId("usage-tab-records"));
    fireEvent.click(screen.getByTestId("usage-tab-board"));
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-dist-group-model")).toBeTruthy());
    expect(screen.getByTestId("usage-dist-group-model")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-trend-group-tool")).toHaveAttribute("aria-pressed", "true");
  });

  it("6. E 卡头摘要：真实 sessions/toolCalls；dashboard 空/不可得时出 —", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    const summary = screen.getByTestId("usage-fold-summary-work");
    expect(summary).toHaveTextContent("42");
    expect(summary).toHaveTextContent("41,412");

    // 空态：工作活动字段全部不可得 ⇒ 卡头摘要 `—`（不是 0）
    cleanup();
    localStorage.setItem("mam-mock-usage", "empty");
    renderPage();
    // 空账本下 A/C 都渲染 usage-empty（B 自己的空态是 usage-trend-empty）⇒ 显式定位
    // A 的那一个：不在分布折叠卡内、也不在趋势卡内。
    const empties = await screen.findAllByTestId("usage-empty");
    const summaryEmpty = empties.find(
      (el) =>
        el.closest('[data-testid="usage-fold-distribution"]') === null &&
        el.closest('[data-testid="usage-trend-card"]') === null
    );
    expect(summaryEmpty).toBeTruthy();
    expect(summaryEmpty).toHaveTextContent("暂无数据");
    // B 趋势卡同样空态、不画测量线（空账本不是一条贴底零线）
    const trendCard = screen.getByTestId("usage-trend-card");
    expect(within(trendCard).getByTestId("usage-trend-empty")).toHaveTextContent("暂无数据");
    expect(within(trendCard).queryByTestId("usage-trend-svg")).toBeNull();
    expect(within(trendCard).queryByTestId("usage-trend-total-edge")).toBeNull();
    const emptySummary = screen.getByTestId("usage-fold-summary-work");
    expect(emptySummary).toHaveTextContent("—");
    expect(emptySummary.textContent).not.toMatch(/\d/);
  });

  it("7. B 分区错误只替换趋势卡体（本地化正文 + 重试），A/C/E 不受影响", async () => {
    const restore = override({
      usage_grouped_trend: () => Promise.reject({ code: "usage-db-failed", detail: "trend boom" }),
    });

    renderPage();
    expect(await screen.findByTestId("usage-trend-error")).toHaveTextContent("trend boom");
    expect(screen.getByTestId("usage-trend-error").textContent).not.toContain("usage-db-failed");
    // A 与 C/E 不受影响
    expect(screen.getByTestId("usage-hero")).toHaveTextContent("203.70万");
    await waitFor(() => expect(screen.getByTestId("usage-dist-group-billingProfile")).toBeTruthy());
    expect(screen.getByTestId("usage-fold-toggle-work")).toBeTruthy();
    // 全局错误卡没有出现（B 的错误留在 B 卡内）
    expect(screen.queryByTestId("usage-error")).toBeNull();

    restore();
  });

  it("8. 趋势错误点重试会重发同维度查询", async () => {
    const restore = override({
      usage_grouped_trend: () => Promise.reject({ code: "usage-db-failed", detail: "trend boom" }),
    });

    renderPage();
    expect(await screen.findByTestId("usage-trend-error")).toHaveTextContent("trend boom");
    const before = callsOf("usage_grouped_trend").length;
    fireEvent.click(screen.getByText("重试"));
    await waitFor(() => expect(callsOf("usage_grouped_trend").length).toBeGreaterThan(before));
    restore();
  });

  it("9. 分区错误隔离：旧 dashboard 失败只拖垮 A/E，B/C 照常", async () => {
    const restore = override({
      usage_dashboard: () => Promise.reject({ code: "usage-db-failed", detail: "dashboard boom" }),
    });

    renderPage();
    expect(await screen.findByTestId("usage-error")).toHaveTextContent("dashboard boom");
    // B 图与 C 行仍渲染（正常夹具）
    await waitFor(() => expect(screen.getByTestId("usage-trend-svg")).toBeTruthy());
    expect(screen.getByTestId("usage-dist-expand")).toBeTruthy();
    // E 展开后显示自己的错误体
    fireEvent.click(screen.getByTestId("usage-fold-toggle-work"));
    expect(screen.getByTestId("usage-fold-content-work")).toHaveTextContent("dashboard boom");

    restore();
  });

  it("10. D 位于 C 后 E 前：默认展开显示费用行且不自动启用定价；可手动收起", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");

    // 顺序：C → D → E
    const folds = screen
      .getAllByTestId(/^usage-fold-/)
      .map((el) => el.dataset.testid)
      .filter((id) => /^usage-fold-(distribution|cost|work)$/.test(id ?? ""));
    expect(folds).toEqual(["usage-fold-distribution", "usage-fold-cost", "usage-fold-work"]);

    // 默认展开（2026-10-20 用户裁决）：正文挂载、费用行直接可见、不自动 setEnabled
    expect(screen.getByTestId("usage-fold-toggle-cost")).toHaveAttribute("aria-expanded", "true");
    await waitFor(() => expect(screen.getByTestId("usage-cost-body")).toBeTruthy());
    // 增量 Task 5：费用三档按钮，默认全部；下表按 model 原投影，费用行来自分组查询
    expect(screen.getByTestId("usage-cost-group-total")).toHaveAttribute("aria-pressed", "true");
    await waitFor(() =>
      expect(screen.getAllByTestId(/^usage-cost-row-/).length).toBeGreaterThan(0)
    );
    expect(callsOf("usage_pricing_set_enabled")).toHaveLength(0);

    // 手动收起后正文卸载（折叠 DOM 契约保留）
    fireEvent.click(screen.getByTestId("usage-fold-toggle-cost"));
    expect(screen.getByTestId("usage-fold-toggle-cost")).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTestId("usage-cost-body")).toBeNull();
  });

  it("11. D 查询失败只替换 D 卡体，A/B/C/E 不受影响", async () => {
    const restore = override({
      usage_grouped_costs: () => Promise.reject({ code: "usage-db-failed", detail: "cost boom" }),
    });

    renderPage();
    await screen.findByTestId("usage-hero");

    // D 默认展开：错误直接可见
    expect(await screen.findByTestId("usage-cost-error")).toHaveTextContent("cost boom");
    // A/B/C/E 照常
    expect(screen.getByTestId("usage-hero")).toHaveTextContent("203.70万");
    expect(screen.getByTestId("usage-trend-card")).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId("usage-dist-group-billingProfile")).toBeTruthy());
    expect(screen.getByTestId("usage-fold-toggle-work")).toBeTruthy();

    restore();
  });

  it("12. 首屏结构：A → B → C 卡头 → D → E，且 C 卡头在 board 中常驻", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");

    const summary = screen.getByTestId("usage-summary-card");
    const trend = screen.getByTestId("usage-trend-card");
    const distribution = screen.getByTestId("usage-fold-distribution");
    const cost = screen.getByTestId("usage-fold-cost");
    const work = screen.getByTestId("usage-fold-work");
    const ordered = [summary, trend, distribution, cost, work];
    for (let i = 1; i < ordered.length; i += 1) {
      // FOLLOWING 位表示 ordered[i] 在 ordered[i-1] 之后
      expect(ordered[i - 1].compareDocumentPosition(ordered[i])).toBe(
        Node.DOCUMENT_POSITION_FOLLOWING
      );
    }
    // C 卡头可见（默认展开），不依赖正文是否在视口内（jsdom 无法测视口）
    expect(within(distribution).getByText("分组分布")).toBeTruthy();
    // A 的 `lg:grid-cols-3` 与趋势图压缩由源码锁（结构断言）
    expect(summary.querySelector(".lg\\:grid-cols-3")).toBeTruthy();
  });

  it("13. 趋势五维按钮固定模型→工具→渠道→项目→全部，切维度只重查该卡", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-trend-group-model")).toBeTruthy());

    const dims = ["model", "tool", "billingProfile", "project", "total"] as const;
    for (const dim of dims) {
      expect(screen.getByTestId(`usage-trend-group-${dim}`)).toHaveAttribute(
        "aria-pressed",
        String(dim === "total")
      );
    }
    const before = callsOf("usage_grouped_trend").length;
    fireEvent.click(screen.getByTestId("usage-trend-group-billingProfile"));
    await waitFor(() =>
      expect(
        callsOf("usage_grouped_trend").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({ range: { preset: "last7d" }, groupBy: "billingProfile" })
        )
      ).toBe(true)
    );
    expect(callsOf("usage_grouped_trend").length).toBeGreaterThan(before);
    expect(screen.getByTestId("usage-trend-group-billingProfile")).toHaveAttribute(
      "aria-pressed",
      "true"
    );
    // A 不联动
    expect(screen.getByTestId("usage-hero")).toHaveTextContent("203.70万");
  });

  it("14. 分组下切各自/堆积与 Top5 展开不换查询；展开不改变总量与槽位", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-trend-svg")).toBeTruthy());
    // 先切到分组视图（默认全部下模式按钮禁用）：全部→模型共用缓存，不新增 IPC。
    fireEvent.click(screen.getByTestId("usage-trend-group-model"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-trend-group-model")).toHaveAttribute("aria-pressed", "true")
    );
    const before = callsOf("usage_grouped_trend").length;
    const total = screen.getByTestId("usage-trend-total").textContent;
    // Task 1：堆积展示改实色柱，不再画总量线；用柱槽/净量对拍展开前后。
    const bars = screen.getAllByTestId("usage-trend-bar").length;

    // 两个模式按钮无障碍名称独立：分组叫「展示方式」，按钮各取自身文案（不复用旧筛选名）
    const modeGroup = screen.getByRole("group", { name: i18n.t("usage.trend.modeGroup") });
    expect(modeGroup).toBeTruthy();
    expect(i18n.t("usage.trend.modeGroup")).not.toBe(i18n.t("usage.trend.mode"));
    expect(
      screen.getByRole("button", { name: i18n.t("usage.trend.modeSeparate") })
    ).toHaveAttribute("data-testid", "usage-trend-mode-separate");
    expect(screen.getByRole("button", { name: i18n.t("usage.trend.modeStacked") })).toHaveAttribute(
      "data-testid",
      "usage-trend-mode-stacked"
    );

    fireEvent.click(screen.getByTestId("usage-trend-mode-separate"));
    expect(screen.getByTestId("usage-trend-mode-separate")).toHaveAttribute("aria-pressed", "true");
    // 独立模式不画总上沿，摘要仍全量
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(total);

    fireEvent.click(screen.getByTestId("usage-trend-mode-stacked"));
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(screen.getAllByTestId("usage-trend-bar")).toHaveLength(bars);
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(total);

    const expand = screen.getByTestId("usage-trend-expand");
    fireEvent.click(expand);
    expect(expand).toHaveAttribute("aria-expanded", "true");
    // 展开只拆灰段：桶槽不变、摘要净值不变、仍无总量线。
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(total);
    expect(callsOf("usage_grouped_trend").length).toBe(before);
  });

  it("15. 键盘：Tab 聚焦首桶、方向键/Home/End/ Escape 同一提示", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    const svg = await screen.findByTestId("usage-trend-svg");
    expect(svg).toHaveAttribute("tabindex", "0");

    fireEvent.focus(svg);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    const first = screen.getByTestId("usage-trend-tooltip").textContent;
    fireEvent.keyDown(svg, { key: "ArrowRight" });
    expect(screen.getByTestId("usage-trend-tooltip").textContent).not.toBe(first);
    fireEvent.keyDown(svg, { key: "Home" });
    expect(screen.getByTestId("usage-trend-tooltip").textContent).toBe(first);
    fireEvent.keyDown(svg, { key: "End" });
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    fireEvent.keyDown(svg, { key: "Escape" });
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
  });

  it("16. 没量到 token：有组但全零 ⇒ 趋势卡空态，不画假测量线", async () => {
    localStorage.setItem("mam-mock-usage", "unmeasured");
    renderPage();
    await screen.findByTestId("usage-hero");
    const trendCard = screen.getByTestId("usage-trend-card");
    await waitFor(() => expect(within(trendCard).getByTestId("usage-trend-empty")).toBeTruthy());
    expect(within(trendCard).queryByTestId("usage-trend-svg")).toBeNull();
    expect(within(trendCard).queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(within(trendCard).queryByTestId("usage-trend-peak")).toBeNull();
  });

  it("18. 三卡维度互相独立、共享范围仍生效：费用三档视图切换只重发费用查询，切范围三卡一起重查", async () => {
    renderPage();
    await screen.findByTestId("usage-hero");
    await waitFor(() => expect(screen.getByTestId("usage-cost-body")).toBeTruthy());
    await waitFor(() => expect(screen.getByTestId("usage-cost-group-total")).toBeTruthy());

    // 默认：趋势全部、分布渠道、费用全部
    expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-dist-group-billingProfile")).toHaveAttribute(
      "aria-pressed",
      "true"
    );
    expect(screen.getByTestId("usage-cost-group-total")).toHaveAttribute("aria-pressed", "true");
    const trendCallsBefore = callsOf("usage_grouped_trend").length;
    const distCallsBefore = callsOf("usage_distribution").length;

    // 切费用视图 → 只重发费用图与费用表查询（图按 view，全部下表按 model 原投影）
    fireEvent.click(screen.getByTestId("usage-cost-group-model"));
    await waitFor(() =>
      expect(
        callsOf("usage_cost_trend").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({
              range: { preset: "last7d" },
              view: "model",
              fallbackRate: "7.2",
            })
        )
      ).toBe(true)
    );
    await waitFor(() =>
      expect(
        callsOf("usage_grouped_costs").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({
              range: { preset: "last7d" },
              groupBy: "model",
              fallbackRate: "7.2",
            })
        )
      ).toBe(true)
    );
    expect(callsOf("usage_grouped_trend").length).toBe(trendCallsBefore);
    expect(callsOf("usage_distribution").length).toBe(distCallsBefore);
    expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-dist-group-billingProfile")).toHaveAttribute(
      "aria-pressed",
      "true"
    );

    // 切分布维度 → 只重发分布查询，费用视图保持 model
    fireEvent.click(screen.getByTestId("usage-dist-group-model"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-dist-group-model")).toHaveAttribute("aria-pressed", "true")
    );
    expect(callsOf("usage_grouped_trend").length).toBe(trendCallsBefore);
    expect(screen.getByTestId("usage-cost-group-model")).toHaveAttribute("aria-pressed", "true");

    // 共享范围：切近 30 天，三卡各按自己的维度重查
    fireEvent.click(screen.getByText("近 30 天"));
    const range = { preset: "last30d" };
    await waitFor(() =>
      expect(
        callsOf("usage_grouped_costs").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({ range, groupBy: "model", fallbackRate: "7.2" })
        )
      ).toBe(true)
    );
    await waitFor(() =>
      expect(
        callsOf("usage_grouped_trend").some(
          (c) => JSON.stringify(c[1]) === JSON.stringify({ range, groupBy: "model" })
        )
      ).toBe(true)
    );
    await waitFor(() =>
      expect(
        callsOf("usage_distribution").some(
          (c) => JSON.stringify(c[1]) === JSON.stringify({ range, groupBy: "model" })
        )
      ).toBe(true)
    );

    // 切范围后三个维度选择都保留
    expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-dist-group-model")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-cost-group-model")).toHaveAttribute("aria-pressed", "true");
  });

  it("17. 实机反馈二轮 ②：工具栏并行单行（看板/记录页签在左、范围条在右），页头区不再吸顶", async () => {
    renderPage();
    await screen.findByTestId("usage-tab-board");

    // 页签对与范围条同处一个 justify-between 行（两行合并为一行）
    const board = screen.getByTestId("usage-tab-board");
    const records = screen.getByTestId("usage-tab-records");
    const row = board.closest(".justify-between") as HTMLElement | null;
    expect(row).not.toBeNull();
    const range = row!.querySelector('[data-testid^="usage-range-"]') as HTMLElement | null;
    expect(range).not.toBeNull();
    expect(row!.contains(board)).toBe(true);
    expect(row!.contains(records)).toBe(true);
    // 单行顺序：看板/记录页签对在前、范围条在后
    expect(board.compareDocumentPosition(range!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(records.compareDocumentPosition(range!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // 去吸顶：页头块保留通栏负边距 + 下边框，但不再 sticky 压屏
    const header = board.closest(".border-b") as HTMLElement | null;
    expect(header).not.toBeNull();
    expect(header!.className).toContain("-mx-4");
    expect(header!.className).not.toContain("sticky");
    expect(header!.className).not.toContain("z-10");
  });
});
