// Task 7（2026-10-20 计划 §4.3）· D 卡单表 `UsageCostTable`（每模型一卡片）+ 展开四列小表
// `UsageCostDetailGrid`（同日用户裁决：明细包在卡片内部、列头实体字、双币原生值 + 虚线换算标记）。
//
// 判据来源（计划 Task 7 TDD 清单 + 2026-10-20 增补裁决）：
//  * 每条模型一张卡片（usage-cost-card-{key}），明细 usage-cost-details-{key} 在卡片内部；
//  * 主表五列内容与顺序：渠道/模型 | 估价 | 总 Token | 缓存命中率 | 计费详情；
//    主表头与明细列头一律 `text-foreground font-medium` 实体字；
//  * 明细列 = 项目 / Token 用量 / 金额 / 单价（usage-cost-table-detail-header）；
//    行 = 新增输入 / 缓存命中 / 输出 / 合计（缓存写有数据才插入）；合计行单价留空；
//  * 估价按显示币种取后端 estimatedUsd/estimatedCny：原生币种无虚线（data-converted="false"），
//    经汇率换算的金额/单价 data-converted="true" + 虚线 class；
//  * 缺价「未估价」绝不显示 $0.00/¥0.00；partial 覆盖文案并入估价列；
//  * 小字只含归一化模型 + 快照获取时间；价格来源 / 模型发布日整行删除；reasons `·` 一行；
//  * 按渠道默认分组（组头无金额小计）、平铺行名含供应商名；`displayModelName` 进行名；
//  * 长名截断 + 容器无横向滚动；展开控件 aria-expanded / aria-controls。
//
// 纪律：语言固定 zh；不查询不取数（行夹具全由 props 给，与 pet/usage-cards 同法）。
import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeAll, describe, expect, it } from "vitest";
import i18n from "@/i18n";
import { Button } from "@/components/ui/button";
import { UsageCostDetailGrid } from "@/components/usage/UsageCostDetailGrid";
import { GroupedCostTable, UsageCostTable } from "@/components/usage/UsageCostTable";
import { organizeCosts } from "@/lib/usage/costRows";
import { useDisplayCurrency } from "@/lib/usage/displayCurrency";
import { fmtTokens } from "@/lib/usage/format";
import type { CostComponent, CostRow, DistributionGroup, UsageCostGroup } from "@/types/usageV2";

const tf = i18n.t.bind(i18n);

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

/** 双币分量夹具：USD 原生 + CNY 值（默认按 7.2 换算并标记；可显式给 CNY 值/改原生标记）。 */
function comp(
  tokens: number,
  unitUsd: string,
  estUsd: string,
  opts: { cnyConverted?: boolean; cnyUnit?: string; cnyAmount?: string } = {}
): CostComponent {
  return {
    tokens,
    unitUsdPerMillion: unitUsd,
    estimatedUsd: estUsd,
    unitCnyPerMillion: opts.cnyUnit ?? String(Number(unitUsd) * 7.2),
    estimatedCny: opts.cnyAmount ?? String(Number(estUsd) * 7.2),
    usdConverted: false,
    cnyConverted: opts.cnyConverted ?? true,
  };
}

function costRow(key: string, opts: Partial<CostRow> = {}): CostRow {
  const tokenUsage = opts.tokenUsage ?? 100;
  return {
    key,
    identity: { sourceId: "codex", observedProvider: null, modelId: "gpt-5" },
    sourceIds: ["codex"],
    billingProfileId: "p1",
    attributionKind: "userAssigned",
    tokenUsage,
    cacheHitRate: 0.2,
    estimatedUsd: "0.1",
    estimatedCny: "0.72",
    usdConverted: false,
    cnyConverted: true,
    status: "priced",
    pricedTokens: tokenUsage,
    unpricedTokens: 0,
    coverageRate: 1,
    statusCny: "priced",
    pricedTokensCny: tokenUsage,
    unpricedTokensCny: 0,
    coverageRateCny: 1,
    pricingReference: { providerId: "openai", modelId: "gpt-5" },
    pricingSnapshotId: "snap",
    pricingBasis: "baseCurrent",
    priceUpdatedAt: 1_700_000_000_000,
    reasons: [],
    components: { input: null, cacheRead: null, cacheWrite: null, output: null },
    channelKey: "bp:p1",
    channelKind: "billingProfile",
    displayProvider: "Profile One",
    observedProviders: [],
    hasEmptyProvider: false,
    normalizedModelId: "gpt-5",
    pricingReleaseDate: "2025-08-07",
    priceOverride: false,
    priceRuleKind: "none",
    timeBreakdown: null,
    displayModelName: null,
    ...opts,
  };
}

/** 单组单行的最小表格夹具（详情行展开后断言小表内容） */
function renderTable(rows: CostRow[], flat = false) {
  return render(
    <UsageCostTable
      t={tf}
      flat={flat}
      groups={[
        {
          key: "g1",
          label: "Profile One",
          items: rows.map((row) => ({ row, channelName: "Profile One" })),
        },
      ]}
    />
  );
}

function detailOf(row: CostRow): HTMLElement {
  fireEvent.click(screen.getByTestId(`usage-cost-table-detail-toggle-${row.key}`));
  return screen.getByTestId(`usage-cost-details-${row.key}`);
}

describe("UsageCostTable · 主表", () => {
  it("Antigravity 费用明细说明缺失的用量，未测缓存写不出零金额", () => {
    const row = costRow("agy", { sourceIds: ["antigravity-unknown"] });
    renderTable([row]);
    const detail = detailOf(row);
    expect(detail).toHaveTextContent("未报告的缓存写入等用量未知");
    expect(within(detail).queryByTestId("usage-cost-table-detail-row-cacheWrite")).toBeNull();
  });

  it("1. 表头五列内容与顺序：名称 | 估价 | 总 Token | 缓存命中率 | 计费详情；实体字", () => {
    renderTable([costRow("r1")]);
    const header = screen.getByTestId("usage-cost-table-header");
    const cols = ["col-name", "col-amount", "col-token", "col-hit", "col-detail"].map((col) =>
      within(header).getByTestId(`usage-cost-table-${col}`)
    );
    expect(cols.map((col) => col.textContent)).toEqual([
      "渠道 / 模型",
      "估价",
      "总 Token",
      "缓存命中率",
      "计费详情",
    ]);
    // 列头为实体字（2026-10-20 用户裁决：text-foreground font-medium）
    expect(header.className).toContain("text-foreground");
    expect(header.className).toContain("font-medium");
  });

  it("2. 每条模型一张卡片；明细区域在卡片内部；aria 语义齐全", () => {
    renderTable([costRow("r1")]);
    // 卡片容器在场；明细（常驻 DOM、收起时 hidden）必须位于卡片内部
    const card = screen.getByTestId("usage-cost-card-r1");
    const toggle = screen.getByTestId("usage-cost-table-detail-toggle-r1");
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(toggle).toHaveAttribute("aria-controls", "usage-cost-details-r1");
    const region = screen.getByTestId("usage-cost-details-r1");
    expect(region).toHaveAttribute("hidden");
    expect(card.contains(region)).toBe(true);
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByTestId("usage-cost-details-r1")).not.toHaveAttribute("hidden");
  });

  it("3. 行内容：金额 / Token 缩写 / 命中率", () => {
    renderTable([costRow("r1", { estimatedUsd: "0.000529", tokenUsage: 160, cacheHitRate: 0.25 })]);
    expect(screen.getByTestId("usage-cost-amount-r1")).toHaveTextContent("$0.000529");
    expect(screen.getByTestId("usage-cost-token-r1")).toHaveTextContent(fmtTokens(160, "zh"));
    expect(screen.getByTestId("usage-cost-hit-r1")).toHaveTextContent("25.0%");
  });

  it("4. 行名 = 自定义供应商名/自定义模型名；displayModelName 优先生效、title 保留原始模型", () => {
    renderTable([costRow("alias", { displayModelName: "GPT-5 主力" }), costRow("plain")], true);
    // 平铺行名含供应商名；自定义模型名优先后端 displayModelName
    expect(screen.getByTestId("usage-cost-name-alias")).toHaveTextContent(
      "Profile One / GPT-5 主力"
    );
    expect(screen.getByTestId("usage-cost-name-plain")).toHaveTextContent("Profile One / gpt-5");
    // title 仍保留原始模型证据（自定义名只在展示层）
    expect(screen.getByTestId("usage-cost-name-alias")).toHaveAttribute(
      "title",
      "Profile One / gpt-5"
    );
  });

  it("5. 缺价行：估价列「未估价」且绝不出现 $0.00；Token 照常；无全局合计元素", () => {
    renderTable([
      costRow("missing", {
        status: "unpriced",
        estimatedUsd: null,
        estimatedCny: null,
        coverageRate: null,
      }),
    ]);
    const amount = screen.getByTestId("usage-cost-amount-missing");
    expect(amount).toHaveTextContent("未估价");
    expect(amount.textContent).not.toContain("$0.00");
    expect(screen.getByTestId("usage-cost-token-missing")).toHaveTextContent("100");
    // 无全局合计 / 渠道小计字段
    expect(screen.queryByTestId(/usage-cost-(total|subtotal)/)).toBeNull();
  });

  it("6. partial：已估价部分并入估价列，覆盖率不再独立成行", () => {
    const row = costRow("partial", {
      status: "partial",
      estimatedUsd: "0.0002",
      estimatedCny: "0.00144",
      coverageRate: 0.5,
    });
    renderTable([row]);
    const amount = screen.getByTestId("usage-cost-amount-partial");
    expect(amount).toHaveTextContent("已估价部分 $0.0002");
    // 覆盖率并入估价列（同一单元格内），独立覆盖率行删除
    expect(within(amount).getByTestId("usage-cost-coverage-partial")).toHaveTextContent("50.0%");
    const details = detailOf(row);
    expect(within(details).queryByText("估价覆盖率")).toBeNull();
  });

  it("7. 按渠道分组：组头只有显示名（无金额小计）；已知渠道行名不带渠道前缀", () => {
    renderTable([costRow("r1"), costRow("r2", { tokenUsage: 50 })]);
    const group = screen.getByTestId("usage-cost-group-g1");
    expect(within(group).getByText("Profile One")).toBeTruthy();
    expect(screen.getByTestId("usage-cost-name-r1")).toHaveTextContent(/^gpt-5$/);
    expect(screen.getByTestId("usage-cost-name-r1")).toHaveAttribute(
      "title",
      "Profile One / gpt-5"
    );
    // 组段没有小计金额
    expect(within(group).queryByTestId(/subtotal/)).toBeNull();
  });

  it("8. 长模型名截断 + 容器无横向滚动", () => {
    renderTable([
      costRow("long", {
        identity: {
          sourceId: "codex",
          observedProvider: null,
          modelId: "gpt-5-with-a-very-long-model-name-that-should-truncate",
        },
      }),
    ]);
    const name = screen.getByTestId("usage-cost-name-long");
    expect(name.className).toContain("truncate");
    expect(screen.getByTestId("usage-cost-table-scroll").className).toContain("overflow-x-hidden");
  });
});

describe("UsageCostTable · 展开明细（卡片内四列小表）", () => {
  it("9. 明细列头四列 = 项目/Token 用量/金额/单价；实体字；行序与合计行单价留空", () => {
    const row = costRow("grid", {
      estimatedUsd: "0.000529",
      tokenUsage: 160,
      components: {
        input: comp(100, "2", "0.0002"),
        cacheRead: comp(20, "0.2", "0.000004"),
        cacheWrite: null,
        output: comp(40, "8", "0.000325"),
      },
    });
    renderTable([row]);
    const grid = within(detailOf(row)).getByTestId("usage-cost-table-detail-grid");

    // 明细列头（2026-10-20 增补）：项目 / Token 用量 / 金额 / 单价，实体字
    const header = within(grid).getByTestId("usage-cost-table-detail-header");
    expect(header.textContent).toContain(tf("usage.costTable.colItem"));
    expect(header.textContent).toContain(tf("usage.costTable.tokenAmount"));
    expect(header.textContent).toContain(tf("usage.costTable.colAmountShort"));
    expect(header.textContent).toContain(tf("usage.costTable.colUnitPrice"));
    expect(header.className).toContain("text-foreground");
    expect(header.className).toContain("font-medium");

    // 行序：新增输入 → 缓存命中 → 输出 → 合计（缓存写无数据 → 不插入缓存写行）
    const rowKeys = ["input", "cacheRead", "output", "total"].map(
      (key) => within(grid).getByTestId(`usage-cost-table-detail-row-${key}`).textContent
    );
    expect(rowKeys[0]).toContain(tf("usage.cost.component.input"));
    expect(rowKeys[1]).toContain(tf("usage.cost.component.cacheRead"));
    expect(rowKeys[2]).toContain(tf("usage.cost.component.output"));
    expect(rowKeys[3]).toContain(tf("usage.costTable.total"));

    // 新增输入行：Token 用量（缩写）/ 金额 / 单价三列
    const inputRow = within(grid).getByTestId("usage-cost-table-detail-row-input");
    expect(inputRow).toHaveTextContent("100");
    expect(inputRow).toHaveTextContent("$0.0002");
    expect(inputRow).toHaveTextContent("2.00 USD / 1M tokens");

    // 合计行：Token 与金额合计；单价单元格留空（—），不出现任何单价
    const totalRow = within(grid).getByTestId("usage-cost-table-detail-row-total");
    expect(totalRow).toHaveTextContent("160");
    expect(totalRow).toHaveTextContent("$0.000529");
    expect(totalRow.textContent).not.toContain("/ 1M tokens");
    expect(totalRow).toHaveTextContent("—");
    // 无缓存写行
    expect(within(grid).queryByTestId("usage-cost-table-detail-row-cacheWrite")).toBeNull();
  });

  it("10. 缓存写有数据时插入在缓存命中与输出之间", () => {
    const row = costRow("cw", {
      components: {
        input: null,
        cacheRead: null,
        cacheWrite: comp(10, "2.5", "0.000025"),
        output: null,
      },
    });
    renderTable([row]);
    const grid = within(detailOf(row)).getByTestId("usage-cost-table-detail-grid");
    const cwRow = within(grid).getByTestId("usage-cost-table-detail-row-cacheWrite");
    expect(cwRow).toHaveTextContent("缓存写");
    expect(cwRow).toHaveTextContent("10");
    expect(cwRow).toHaveTextContent("2.50 USD / 1M tokens");
    // 行序：缓存命中 → 缓存写 → 输出
    const order = ["cacheRead", "cacheWrite", "output"].map((key) =>
      within(grid).getByTestId(`usage-cost-table-detail-row-${key}`)
    );
    for (let i = 1; i < order.length; i += 1) {
      expect(order[i - 1].compareDocumentPosition(order[i])).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    }
  });

  it("11. 无数据的 component 三列显示 —（不是 0、不是该部分未估价）", () => {
    const row = costRow("nullcomp", {
      status: "priced",
      components: {
        input: null,
        cacheRead: null,
        cacheWrite: null,
        output: comp(30, "10", "0.0003"),
      },
    });
    renderTable([row]);
    const grid = within(detailOf(row)).getByTestId("usage-cost-table-detail-grid");
    const inputRow = within(grid).getByTestId("usage-cost-table-detail-row-input");
    expect(inputRow).toHaveTextContent("—");
    expect(inputRow.textContent).not.toContain("$0.00");
    expect(inputRow.textContent).not.toContain("该部分未估价");
  });

  it("12. 币种虚线契约：CNY 换算分量 data-converted=true + 虚线 class；原生人民币价正常显示", () => {
    // 显示币种 CNY：行金额与分量经汇率换算（cnyConverted=true）→ 虚线标记；
    // 原生人民币价分量（cnyConverted=false）→ 正常显示不加线。
    localStorage.setItem("usage.displayCurrency", "cny");
    const row = costRow("conv", {
      estimatedUsd: "0.0002",
      estimatedCny: "0.00144",
      usdConverted: false,
      cnyConverted: true,
      components: {
        input: comp(100, "2", "0.0002", { cnyUnit: "14.4", cnyAmount: "0.00144" }), // 换算
        cacheRead: comp(20, "0.2", "0.000004", {
          cnyConverted: false, // 原生人民币价
          cnyUnit: "1.44",
          cnyAmount: "0.0000288",
        }),
        cacheWrite: null,
        output: null,
      },
    });
    renderTable([row]);
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-conv"));
    const grid = within(screen.getByTestId("usage-cost-details-conv")).getByTestId(
      "usage-cost-table-detail-grid"
    );
    // 金额取后端原生 CNY（不再乘汇率）
    const inputRow = within(grid).getByTestId("usage-cost-table-detail-row-input");
    expect(inputRow).toHaveTextContent("¥0.00144");
    expect(inputRow).toHaveTextContent("14.40 CNY / 1M tokens");
    // 换算分量：data-converted=true + 虚线下划线 class
    const convertedSpan = inputRow.querySelector('[data-converted="true"]');
    expect(convertedSpan).toBeTruthy();
    expect(convertedSpan?.className).toContain("decoration-dashed");
    // 原生人民币分量：正常显示（单价取原生 CNY 值），无换算标记
    const nativeRow = within(grid).getByTestId("usage-cost-table-detail-row-cacheRead");
    expect(nativeRow).toHaveTextContent("1.44 CNY / 1M tokens");
    expect(nativeRow.querySelector('[data-converted="true"]')).toBeNull();
    expect(nativeRow.querySelector('[data-converted="false"]')).toBeTruthy();
    localStorage.removeItem("usage.displayCurrency");
  });
});

describe("UsageCostTable · 小字区", () => {
  it("13. 小字只含归一化模型 + 快照获取时间；价格来源/模型发布日整行删除", () => {
    const row = costRow("foot", {
      normalizedModelId: "gpt-5",
      priceUpdatedAt: 1_700_000_000_000,
      pricingReleaseDate: "2025-08-07",
      pricingReference: { providerId: "openai", modelId: "gpt-5" },
    });
    renderTable([row]);
    const details = detailOf(row);
    const footnote = within(details).getByTestId(`usage-cost-table-footnote-${row.key}`);
    expect(footnote).toHaveTextContent("归一化模型");
    expect(footnote).toHaveTextContent("gpt-5");
    expect(footnote).toHaveTextContent("快照获取时间");
    // 一行内同时给出（`·` 分割）
    expect(footnote.textContent).toContain("·");
    // 价格来源 / 模型发布日删除
    expect(details.textContent).not.toContain("价格来源");
    expect(details.textContent).not.toContain("模型发布日");
    expect(details.textContent).not.toContain("模型发布日不是价格数据日期");
  });

  it("14. 不准确原因合并一行用 · 分割；无 reasons 不渲染该行", () => {
    const row = costRow("reasons", {
      reasons: ["unpricedComponent", "noPrice"],
    });
    const first = renderTable([row]);
    const reasons = within(detailOf(row)).getByTestId(`usage-cost-table-reasons-${row.key}`);
    expect(reasons.textContent).toContain("部分计费桶不可估价 · 缺少参考价");
    // 不再是 <ul> 列表
    expect(reasons.querySelector("li")).toBeNull();
    first.unmount();

    // 无 reasons 行：小字区不渲染原因行
    const clean = costRow("clean", { reasons: [] });
    renderTable([clean]);
    detailOf(clean);
    expect(screen.queryByTestId("usage-cost-table-reasons-clean")).toBeNull();
  });

  it("15. pricingBasis 文案保留一行；priceOverride 徽标保留", () => {
    const row = costRow("basis", { pricingBasis: "userOverride", priceOverride: true });
    renderTable([row]);
    const details = detailOf(row);
    expect(details).toHaveTextContent(tf("usage.cost.userOverride"));
    expect(details).not.toHaveTextContent(tf("usage.cost.baseCurrent"));
    expect(screen.getByTestId("usage-cost-override-basis")).toHaveTextContent(
      tf("usage.cost.priceOverride")
    );
  });

  it("15b. 分时规则：行名旁分时徽标 + 详情 Token 分布；非分时行不显示", () => {
    const timed = costRow("timed", {
      priceRuleKind: "time",
      priceOverride: true,
      timeBreakdown: { peakTokens: 1234, offpeakTokens: 500, dailyFallbackTokens: 20 },
    });
    renderTable([timed]);

    // 徽标在名称列、带说明 title；固定价/无规则行没有该徽标
    const badge = screen.getByTestId("usage-cost-time-badge-timed");
    expect(badge).toHaveTextContent(tf("usage.cost.timeRule"));
    expect(badge).toHaveAttribute("title", tf("usage.cost.timeRuleHint"));

    const details = detailOf(timed);
    const breakdown = within(details).getByTestId("usage-cost-time-breakdown-timed");
    expect(breakdown).toHaveTextContent(
      tf("usage.cost.timeBreakdown", {
        peak: fmtTokens(1234),
        offpeak: fmtTokens(500),
        fallback: fmtTokens(20),
      })
    );
    // 琥珀色提示（与规则类型视觉一致）
    expect(breakdown.className).toContain("amber-700");

    // 固定价行：有覆盖徽标但无分时徽标/分布
    const fixed = costRow("fixed", { priceRuleKind: "fixed", priceOverride: true });
    renderTable([fixed]);
    expect(screen.queryByTestId("usage-cost-time-badge-fixed")).toBeNull();
    const fixedDetails = detailOf(fixed);
    expect(screen.queryByTestId("usage-cost-time-breakdown-fixed")).toBeNull();
    expect(within(fixedDetails).getByTestId("usage-cost-override-fixed")).toBeInTheDocument();
  });
});

describe("UsageCostDetailGrid", () => {
  it("16. 缺价行单价列：无 unitUsd 可解析时显示 —（绝不显示 $0）", () => {
    render(<UsageCostDetailGrid row={costRow("gridonly")} t={tf} />);
    const grid = screen.getByTestId("usage-cost-table-detail-grid");
    // 全 null components：四行中 component 行的三列都是 —，合计行金额也是 —
    const totalRow = within(grid).getByTestId("usage-cost-table-detail-row-total");
    expect(totalRow.textContent).not.toContain("$0.00");
  });
});

describe("organizeCosts · 平铺模式（按模型视图）", () => {
  it("17. 平铺直接返回单组、Token 降序；渠道视图逻辑保留", () => {
    const rows = [
      costRow("k1", { tokenUsage: 100 }),
      costRow("k2", { tokenUsage: 300 }),
      costRow("k3", { tokenUsage: 200 }),
    ];
    const flat = organizeCosts(rows, "flat");
    expect(flat).toHaveLength(1);
    expect(flat[0].rows.map((r) => r.key)).toEqual(["k2", "k3", "k1"]);

    const channel = organizeCosts(rows, "channel");
    expect(channel).toHaveLength(1);
    expect(channel[0].label).toBe("Profile One");
    expect(channel[0].rows).toHaveLength(3);
  });
});

// ── 2026-12-09 Task 5 focused fix：父组摘要行 + 逐工具明细证据 ──────────────
//
// 审阅裁决（Blocker）：分组费用表不得只显示明细行——每个「当前维度」的父组必须先直接
// 展示后端已算好的组摘要（Token / 当前币种金额 / 状态 / 覆盖率 / 换算标识），正量缺价
// 不填零；禁止的是全卡总额或额外渠道小计，不是当前维度行金额。明细原样保留在组下可展开。

function groupRow(
  key: string,
  opts: Partial<UsageCostGroup> & { rows?: CostRow[] } = {}
): UsageCostGroup {
  const rows = opts.rows ?? [costRow(`${key}|row`)];
  return {
    key,
    label: opts.label ?? key,
    sourceIds: ["codex"],
    billingProfileId: null,
    attributionKind: "observed",
    channelKey: "provider:OpenAI",
    channelKind: "alias",
    displayProvider: "OpenAI",
    observedProvider: "openai",
    observedProviders: ["openai"],
    hasEmptyProvider: false,
    modelId: "gpt-5",
    tokenUsage: opts.tokenUsage ?? 100,
    cacheHitRate: 0.2,
    estimatedUsd: "1",
    estimatedCny: "7.2",
    usdConverted: false,
    cnyConverted: true,
    status: "priced",
    statusCny: "priced",
    pricedTokens: opts.tokenUsage ?? 100,
    unpricedTokens: 0,
    coverageRate: 1,
    pricedTokensCny: opts.tokenUsage ?? 100,
    unpricedTokensCny: 0,
    coverageRateCny: 1,
    displayModelName: null,
    rows,
    ...opts,
  };
}

function renderGroupedTable(
  groups: UsageCostGroup[],
  groupBy: DistributionGroup = "billingProfile"
) {
  return render(<GroupedCostTable t={tf} groupBy={groupBy} groups={groups} />);
}

/** 币种切换挂具：挂 `useDisplayCurrency` 的 setter，验证组摘要跟随显示币种。 */
function CurrencyHarness({ groups }: { groups: UsageCostGroup[] }) {
  const { currency, setCurrency } = useDisplayCurrency();
  return (
    <>
      <Button data-testid="currency-cny" onClick={() => setCurrency("cny")}>
        CNY
      </Button>
      <span data-testid="currency-now">{currency}</span>
      <GroupedCostTable t={tf} groupBy="billingProfile" groups={groups} />
    </>
  );
}

describe("GroupedCostTable · 父组摘要行（focused fix）", () => {
  it("18. 每个父组直接显示 Token / 当前币种金额 / 覆盖率：Codex $1 + Claude $6 → 300 万 / $7 / 部分覆盖", () => {
    // 同一模型（provider:OpenAI / gpt-5）由 codex 与 claude 两条参考价组成：
    // 100 万 × $1 + 200 万 × $6 = 300 万 Token / $7；组级状态 partial（其中一条缺价分量）。
    const codexRow = costRow("openai|codex", {
      tokenUsage: 1_000_000,
      estimatedUsd: "1",
      estimatedCny: "7.2",
      pricingReference: { providerId: "openai", modelId: "gpt-5" },
      identity: { sourceId: "codex", observedProvider: "openai", modelId: "gpt-5" },
      sourceIds: ["codex"],
    });
    const claudeRow = costRow("openai|claude", {
      tokenUsage: 2_000_000,
      estimatedUsd: "6",
      estimatedCny: "43.2",
      pricingReference: { providerId: "openai", modelId: "gpt-5" },
      identity: { sourceId: "claude", observedProvider: "openai", modelId: "gpt-5" },
      sourceIds: ["claude"],
    });
    const group = groupRow("channel:provider:OpenAI", {
      tokenUsage: 3_000_000,
      estimatedUsd: "7",
      estimatedCny: "50.4",
      status: "partial",
      statusCny: "partial",
      pricedTokens: 3_000_000,
      unpricedTokens: 500_000,
      coverageRate: 0.857,
      coverageRateCny: 0.857,
      rows: [codexRow, claudeRow],
    });
    renderGroupedTable([group]);

    // 组摘要行：后端摘要值原样显示（前端不重算 Token/金额/覆盖率）
    const summary = screen.getByTestId("usage-cost-group-summary-channel:provider:OpenAI");
    expect(summary).toHaveTextContent("300.00万"); // fmtTokens(3_000_000)
    expect(summary).toHaveTextContent("$7.00");
    expect(summary).toHaveTextContent("已估价部分 $7.00"); // partial 文案
    expect(summary).toHaveTextContent("85.7%"); // 覆盖率取后端 coverageRate
    // 组行不是全卡总计：只有一个组，且无 total/subtotal testid
    expect(screen.queryByTestId(/usage-cost-(total|subtotal)/)).toBeNull();
  });

  it("19. 正量缺价组：金额显示「未估价」、不填 $0.00；Token/覆盖率如实；0 覆盖率显示 —（不是 0%）", () => {
    const missing = groupRow("channel:unassigned", {
      tokenUsage: 400_000,
      estimatedUsd: null,
      estimatedCny: null,
      status: "unpriced",
      statusCny: "unpriced",
      pricedTokens: 0,
      unpricedTokens: 400_000,
      coverageRate: null,
      coverageRateCny: null,
      rows: [costRow("u-row", { tokenUsage: 400_000, estimatedUsd: null, status: "unpriced" })],
    });
    renderGroupedTable([missing]);
    const summary = screen.getByTestId("usage-cost-group-summary-channel:unassigned");
    expect(summary).toHaveTextContent("未估价");
    expect(summary.textContent).not.toContain("$0.00");
    expect(summary).toHaveTextContent("40.00万");
    // 覆盖率不可得：单元格是 —，不是 0%（命中率 20.0% 合法存在，故只断言覆盖率单元格）
    expect(
      screen.getByTestId("usage-cost-group-summary-coverage-channel:unassigned").textContent
    ).toBe("—");
  });

  it("20. 双币种独立：USD/CNY 各自取 estimatedUsd/Cny 与 status/coverage/换算标识，切币不改组摘要重算", () => {
    const group = groupRow("channel:bp:p1", {
      tokenUsage: 1_500_000,
      estimatedUsd: "0.1",
      estimatedCny: "0.72",
      usdConverted: false,
      cnyConverted: false, // 原生人民币价：无虚线
      statusCny: "partial",
      coverageRateCny: 0.6,
      coverageRate: 1,
      rows: [],
    });
    render(<CurrencyHarness groups={[group]} />);
    const summary = () => screen.getByTestId("usage-cost-group-summary-channel:bp:p1");
    // 默认 USD：原生金额与完整覆盖
    expect(summary()).toHaveTextContent("$0.10");
    expect(summary()).toHaveTextContent("估价覆盖率 100.0%");
    expect(summary().querySelector('[data-converted="true"]')).toBeNull();

    // 切 CNY：金额/状态/覆盖率全部换 CNY 口径；原生 CNY 不加换算虚线
    fireEvent.click(screen.getByTestId("currency-cny"));
    expect(summary()).toHaveTextContent("¥0.72");
    expect(summary()).toHaveTextContent("已估价部分 ¥0.72");
    expect(summary()).toHaveTextContent("60.0%");
    expect(summary().querySelector('[data-converted="true"]')).toBeNull();
    localStorage.clear();
  });

  it("21. 组摘要保留前五/稳定次序，行下仍可展开原明细；明细同模型可区分 Codex/Claude 并给出 pricingReference 证据", () => {
    const codexRow = costRow("openai|codex", {
      tokenUsage: 1_000_000,
      estimatedUsd: "1",
      pricingReference: { providerId: "openai", modelId: "gpt-5" },
      identity: { sourceId: "codex", observedProvider: "openai", modelId: "gpt-5" },
      sourceIds: ["codex"],
    });
    const claudeRow = costRow("openai|claude", {
      tokenUsage: 2_000_000,
      estimatedUsd: "6",
      pricingReference: { providerId: "openai", modelId: "gpt-5" },
      identity: { sourceId: "claude", observedProvider: "openai", modelId: "gpt-5" },
      sourceIds: ["claude"],
    });
    const groups = [
      groupRow("channel:provider:Other", {
        tokenUsage: 100,
        displayProvider: "Other",
        rows: [costRow("other|row")],
      }),
      groupRow("channel:provider:OpenAI", {
        tokenUsage: 3_000_000,
        rows: [codexRow, claudeRow],
      }),
    ];
    renderGroupedTable(groups);

    // 组次序由调用方传入（costGroupsView 已排序），表不重排
    const labels = screen.getAllByTestId(/^usage-cost-group-label-/).map((el) => el.textContent);
    expect(labels).toEqual(["Other", "OpenAI"]);

    // 同模型两条明细：行名带工具来源（Codex / Claude），不是两条一样的 gpt-5
    expect(screen.getByTestId("usage-cost-name-openai|codex")).toHaveTextContent("Codex");
    expect(screen.getByTestId("usage-cost-name-openai|claude")).toHaveTextContent("Claude");
    expect(screen.getByTestId("usage-cost-name-openai|codex").textContent).toContain("gpt-5");
    expect(screen.getByTestId("usage-cost-name-openai|claude").textContent).toContain("gpt-5");

    // 原明细仍可展开：计费详情小表 + pricingReference 证据行
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-openai|codex"));
    const details = screen.getByTestId("usage-cost-details-openai|codex");
    expect(within(details).getByTestId("usage-cost-table-detail-grid")).toBeTruthy();
    expect(
      within(details).getByTestId("usage-cost-table-reference-openai|codex")
    ).toHaveTextContent("openai / gpt-5");
    // 组摘要行本身不放计费详情按钮（详情只在明细行）
    expect(
      within(screen.getByTestId("usage-cost-group-summary-channel:provider:OpenAI")).queryByTestId(
        /usage-cost-table-detail-toggle/
      )
    ).toBeNull();
  });
});

describe("GroupedCostTable · 末轮修复（ambiguous 双工具 / coverage 0 / 候选 reference）", () => {
  /** ambiguous 渠道的同一模型两条明细：同 provider、不同工具、不同参考价。 */
  function ambiguousPair() {
    const codexRow = costRow("amb|codex", {
      tokenUsage: 1_000_000,
      estimatedUsd: "1",
      estimatedCny: "7.2",
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProviders: ["openai"],
      identity: { sourceId: "codex", observedProvider: "openai", modelId: "m" },
      sourceIds: ["codex"],
      pricingReference: { providerId: "openai", modelId: "m" },
    });
    const claudeRow = costRow("amb|claude", {
      tokenUsage: 2_000_000,
      estimatedUsd: "6.5",
      estimatedCny: "46.8",
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProviders: ["openai"],
      identity: { sourceId: "claude", observedProvider: "openai", modelId: "m" },
      sourceIds: ["claude"],
      pricingReference: { providerId: "openai", modelId: "m-alias" },
    });
    const group = groupRow("channel:ambiguous", {
      tokenUsage: 3_000_000,
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: null,
      observedProviders: ["openai"],
      modelId: "m",
      rows: [codexRow, claudeRow],
    });
    return { group, codexRow, claudeRow };
  }

  it("22. ambiguous「可能混合」：contextOnly 是 provider 不能抹掉计算出的工具前缀；两条明细同时保留工具、模型与各自 reference", () => {
    const { group } = ambiguousPair();
    renderGroupedTable([group], "billingProfile");

    // 渠道维组头 = 渠道可能混合；两条行名都必须出现工具标签（此前被 contextOnly 吞掉）
    expect(screen.getByTestId("usage-cost-group-label-channel:ambiguous")).toHaveTextContent(
      "渠道可能混合"
    );
    const codex = screen.getByTestId("usage-cost-name-amb|codex");
    const claude = screen.getByTestId("usage-cost-name-amb|claude");
    expect(codex).toHaveTextContent("Codex");
    expect(claude).toHaveTextContent("Claude");
    expect(codex).toHaveTextContent("/ m");
    expect(claude).toHaveTextContent("/ m");
    // provider 证据仍在（openai），工具前缀不覆盖它
    expect(codex).toHaveTextContent("openai");
    expect(claude).toHaveTextContent("openai");
    // 两条行名互不相同（可区分）
    expect(codex.textContent).not.toBe(claude.textContent);

    // 两个不同参考价：展开后各自 reference 行独立显示
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-amb|codex"));
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-amb|claude"));
    expect(screen.getByTestId("usage-cost-table-reference-amb|codex")).toHaveTextContent(
      "openai / m"
    );
    expect(screen.getByTestId("usage-cost-table-reference-amb|claude")).toHaveTextContent(
      "openai / m-alias"
    );
  });

  it("23. 正量未估价且 coverageRate=0：金额「未估价」、覆盖显示 0%（只有 null 才显示 —），USD/CNY 各自独立", () => {
    // USD 口径：正量、未估价、后端 coverageRate = 0（不是 null）→ 覆盖率必须显示 0.0%。
    // CNY 口径独立：amount 与覆盖均不可得（null）→ 金额未估价、覆盖 —。
    const zeroCoverage = groupRow("channel:provider:OpenAI", {
      tokenUsage: 500_000,
      estimatedUsd: null,
      estimatedCny: null,
      status: "unpriced",
      statusCny: "unpriced",
      coverageRate: 0,
      coverageRateCny: null,
      pricedTokens: 0,
      unpricedTokens: 500_000,
      rows: [],
    });
    render(<CurrencyHarness groups={[zeroCoverage]} />);
    const summary = () => screen.getByTestId("usage-cost-group-summary-channel:provider:OpenAI");
    expect(summary()).toHaveTextContent("未估价");
    expect(summary().textContent).not.toContain("$0.00");
    expect(
      screen.getByTestId("usage-cost-group-summary-coverage-channel:provider:OpenAI").textContent
    ).toBe("估价覆盖率 0.0%");

    fireEvent.click(screen.getByTestId("currency-cny"));
    expect(summary()).toHaveTextContent("未估价");
    expect(
      screen.getByTestId("usage-cost-group-summary-coverage-channel:provider:OpenAI").textContent
    ).toBe("—");
    localStorage.clear();
  });

  it("24. 候选 reference 未命中（PricingBasis insufficient + noPrice）标「未命中的价格引用」，不冒充价格来源", () => {
    const missRow = costRow("amb|miss", {
      tokenUsage: 300_000,
      estimatedUsd: null,
      estimatedCny: null,
      status: "unpriced",
      statusCny: "unpriced",
      pricingBasis: "insufficient",
      pricingSnapshotId: null,
      normalizedModelId: null,
      reasons: ["noPrice"],
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProviders: ["openai"],
      identity: { sourceId: "codex", observedProvider: "openai", modelId: "unknown-m" },
      sourceIds: ["codex"],
      pricingReference: { providerId: "openai", modelId: "m-not-in-catalog" },
    });
    const group = groupRow("channel:ambiguous", {
      tokenUsage: 300_000,
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: null,
      observedProviders: ["openai"],
      modelId: "unknown-m",
      rows: [missRow],
    });
    renderGroupedTable([group], "billingProfile");

    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-amb|miss"));
    const ref = screen.getByTestId("usage-cost-table-reference-amb|miss");
    expect(ref).toHaveTextContent(tf("usage.cost.pricingReferenceMiss"));
    expect(ref).toHaveTextContent("openai / m-not-in-catalog");
    expect(ref.textContent).not.toContain(tf("usage.cost.pricingSource"));
  });

  it("24b. 目录条目存在但全缺价（normalizedModelId 非空）保守标「价格参考」，不冒充命中来源", () => {
    const candidateRow = costRow("amb|candidate", {
      tokenUsage: 200_000,
      estimatedUsd: null,
      estimatedCny: null,
      status: "unpriced",
      statusCny: "unpriced",
      pricingBasis: "insufficient",
      pricingSnapshotId: null,
      normalizedModelId: "m",
      reasons: ["noPrice"],
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProviders: ["openai"],
      identity: { sourceId: "claude", observedProvider: "openai", modelId: "m" },
      sourceIds: ["claude"],
      pricingReference: { providerId: "openai", modelId: "m" },
    });
    const group = groupRow("channel:ambiguous", {
      tokenUsage: 200_000,
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: null,
      observedProviders: ["openai"],
      modelId: "m",
      rows: [candidateRow],
    });
    renderGroupedTable([group], "billingProfile");
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-amb|candidate"));
    const ref = screen.getByTestId("usage-cost-table-reference-amb|candidate");
    expect(ref).toHaveTextContent(tf("usage.cost.pricingReferenceCandidate"));
    expect(ref.textContent).not.toContain(tf("usage.cost.pricingReferenceMiss"));
    expect(ref.textContent).not.toContain(tf("usage.cost.pricingSource"));
  });

  it("26a. unassigned 真工具上下文已带同一工具：省略重复前缀（结构去重保留原行为）", () => {
    const codexRow = costRow("una|codex", {
      tokenUsage: 1_000_000,
      channelKey: "unassigned",
      channelKind: "unassigned",
      displayProvider: null,
      observedProvider: null,
      observedProviders: [],
      hasEmptyProvider: true,
      identity: { sourceId: "codex", observedProvider: null, modelId: "m" },
      sourceIds: ["codex"],
    });
    const claudeRow = costRow("una|claude", {
      tokenUsage: 2_000_000,
      channelKey: "unassigned",
      channelKind: "unassigned",
      displayProvider: null,
      observedProvider: null,
      observedProviders: [],
      hasEmptyProvider: true,
      identity: { sourceId: "claude", observedProvider: null, modelId: "m" },
      sourceIds: ["claude"],
    });
    const group = groupRow("channel:unassigned", {
      tokenUsage: 3_000_000,
      channelKey: "unassigned",
      channelKind: "unassigned",
      displayProvider: null,
      observedProvider: null,
      observedProviders: [],
      hasEmptyProvider: true,
      modelId: "m",
      rows: [codexRow, claudeRow],
    });
    renderGroupedTable([group], "billingProfile");

    const codex = screen.getByTestId("usage-cost-name-una|codex");
    const claude = screen.getByTestId("usage-cost-name-una|claude");
    // 上下文本身是工具身份 ⇒ 不再叠加第二份同名前缀
    expect(codex.textContent).toBe("Codex / m");
    expect(claude.textContent).toBe("Claude / m");
    expect(codex.textContent).not.toContain("Codex / Codex");
    expect(claude.textContent).not.toContain("Claude / Claude");
  });

  it("26. ambiguous 同模型两条 raw provider 都叫 CodexClaude：不得用文本包含抑制工具前缀（结构化上下文才可去重）", () => {
    // 反例：provider 文本 "CodexClaude" 同时包含 "Codex" 与 "Claude"，
    // 文本 includes 会把两条工具前缀都误判为「已带同一工具」而丢掉。
    const codexRow = costRow("amb-cc|codex", {
      tokenUsage: 1_000_000,
      estimatedUsd: "1",
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: "CodexClaude",
      observedProviders: ["CodexClaude"],
      identity: { sourceId: "codex", observedProvider: "CodexClaude", modelId: "m" },
      sourceIds: ["codex"],
      pricingReference: { providerId: "openai", modelId: "m" },
    });
    const claudeRow = costRow("amb-cc|claude", {
      tokenUsage: 2_000_000,
      estimatedUsd: "6",
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: "CodexClaude",
      observedProviders: ["CodexClaude"],
      identity: { sourceId: "claude", observedProvider: "CodexClaude", modelId: "m" },
      sourceIds: ["claude"],
      pricingReference: { providerId: "openai", modelId: "m-alias" },
    });
    const group = groupRow("channel:ambiguous", {
      tokenUsage: 3_000_000,
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: null,
      observedProviders: ["CodexClaude"],
      modelId: "m",
      rows: [codexRow, claudeRow],
    });
    renderGroupedTable([group], "billingProfile");

    const codex = screen.getByTestId("usage-cost-name-amb-cc|codex");
    const claude = screen.getByTestId("usage-cost-name-amb-cc|claude");
    // 两条都必须保留各自的工具前缀，且 provider 文本仍是 CodexClaude
    expect(codex).toHaveTextContent("Codex /");
    expect(claude).toHaveTextContent("Claude /");
    expect(codex).toHaveTextContent("CodexClaude");
    expect(claude).toHaveTextContent("CodexClaude");
    expect(codex.textContent).not.toBe(claude.textContent);
  });

  it("25. 真正命中的 reference 仍标「价格来源」（与未命中区分）", () => {
    const hitRow = costRow("amb|hit", {
      estimatedUsd: "0.5",
      pricingBasis: "baseCurrent",
      pricingSnapshotId: "snap-1",
      reasons: [],
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProviders: ["openai"],
      identity: { sourceId: "codex", observedProvider: "openai", modelId: "m" },
      sourceIds: ["codex"],
      pricingReference: { providerId: "openai", modelId: "m" },
    });
    const group = groupRow("channel:ambiguous", {
      tokenUsage: 100,
      channelKey: "ambiguous",
      channelKind: "ambiguous",
      displayProvider: null,
      observedProvider: null,
      observedProviders: ["openai"],
      modelId: "m",
      rows: [hitRow],
    });
    renderGroupedTable([group], "billingProfile");
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-amb|hit"));
    const ref = screen.getByTestId("usage-cost-table-reference-amb|hit");
    expect(ref).toHaveTextContent(tf("usage.cost.pricingSource"));
    expect(ref).not.toHaveTextContent(tf("usage.cost.pricingReferenceMiss"));
  });
});
