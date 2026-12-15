// Task 1 · 共用图形纯层门禁：配色对、SVG 柱基元与数据守恒。
//
// 纪律：
//  * 本文件只测不依赖 DOM / Token / 价格的纯函数，费用卡（Task 5）可直接复用同一组基元。
//  * 色号逐值对照最终交互 HTML：前五精确色对、尾部 4→2+2、超示例色坡插值、其他专用灰。
//  * 柱几何从零轴分向堆积：正段向上、负段向下，段高 = 两端坐标差的绝对值；净量另算。
//  * 折叠/展开共用槽位、全量正负外沿与净值；折叠 Other 有两条同色正负段。
import { describe, expect, it } from "vitest";
import {
  OTHER_COLOR_PAIR,
  OTHER_COLOR_VAR_PAIR,
  SERIES_BAR_VAR,
  SERIES_COLOR_VAR,
  TAIL_COOL_RAMP,
  TAIL_WARM_RAMP,
  TOP_N,
  TREND_PALETTE,
  barWidthOf,
  buildBarColumns,
  equalSlotCenters,
  mixInk,
  paletteAt,
  paletteVarsAt,
  sampleRamp,
  signedStackBounds,
  type TrendSeriesInput,
} from "@/lib/usage/trendGeometry";

/** 造一组纯数值系列（颜色只作柱面填充标识，不含 Token 语义）。 */
function input(
  key: string,
  values: number[],
  color = "#000000",
  isOther = false,
  components?: { positive: number[]; negative: number[] }
): TrendSeriesInput {
  return {
    key,
    values,
    color,
    isOther,
    positiveValues: components?.positive,
    negativeValues: components?.negative,
  };
}

const zeroY = 100;
const y = (value: number): number => zeroY - value * 10;

describe("trend-geometry 配色对（最终 HTML 精确色号）", () => {
  it("1. 前五精确色对：左深折线、右亮柱面，冷暖顺序红→黄→绿→蓝→紫", () => {
    expect(TREND_PALETTE).toEqual([
      { line: "#aa3652", bar: "#de667b" },
      { line: "#946b15", bar: "#edce83" },
      { line: "#39734b", bar: "#beddba" },
      { line: "#426ea1", bar: "#aac3df" },
      { line: "#7a43a6", bar: "#b885d5" },
    ]);
    for (let rank = 0; rank < TOP_N; rank += 1) {
      expect(paletteAt(rank, 9)).toEqual(TREND_PALETTE[rank]);
      expect(paletteVarsAt(rank, 9)).toEqual({
        line: SERIES_COLOR_VAR[rank],
        bar: SERIES_BAR_VAR[rank],
      });
    }
  });

  it("2. 其他专用灰：折线/柱面均与前五及尾部锚点不同，Unknown 不撞 Other", () => {
    expect(OTHER_COLOR_PAIR).toEqual({ line: "#7d8799", bar: "#c0c6d0" });
    expect(OTHER_COLOR_VAR_PAIR).toEqual({
      line: "var(--usage-series-other)",
      bar: "var(--usage-series-other-bar)",
    });
    const all = [...TREND_PALETTE, ...TAIL_COOL_RAMP, ...TAIL_WARM_RAMP];
    for (const pair of all) {
      expect(pair.line).not.toBe(OTHER_COLOR_PAIR.line);
      expect(pair.bar).not.toBe(OTHER_COLOR_PAIR.bar);
    }
    // 普通系列（包括名为 unknown 的未知身份）按排名取普通色，不取 Other 灰。
    expect(paletteAt(0, 2).bar).not.toBe(OTHER_COLOR_PAIR.bar);
    expect(paletteVarsAt(0, 2).bar).not.toBe(OTHER_COLOR_VAR_PAIR.bar);
  });

  it("3. 尾部 4 个 = 2 冷 + 2 暖；先冷紫过渡再灰粉到暖橙，不跳回鲜红", () => {
    const count = TOP_N + 4;
    const tail = Array.from({ length: 4 }, (_, i) => paletteAt(TOP_N + i, count));
    expect(tail).toEqual([
      { line: "#505aa0", bar: "#979eda" },
      { line: "#715a8d", bar: "#a89ac9" },
      { line: "#a24f72", bar: "#d58eaa" },
      { line: "#a24f50", bar: "#e7a2a2" },
    ]);
    expect(tail[0].line).toBe(TAIL_COOL_RAMP[0].line);
    expect(tail[1].bar).toBe(TAIL_COOL_RAMP[1].bar);
    expect(tail[2].line).toBe(TAIL_WARM_RAMP[0].line);
    expect(tail[3].bar).toBe(TAIL_WARM_RAMP[1].bar);
    // 同数据稳定：同 rank / count 多次调用逐值相等。
    expect(paletteAt(TOP_N + 1, count)).toEqual(paletteAt(TOP_N + 1, count));
  });

  it("4. 超示例色坡：两侧等分并在锚点间插值，不返回示例端点", () => {
    // 8 个尾部 = 4 冷 + 4 暖，超过每侧 3 个示例色 ⇒ 必须插值取样。
    const count = TOP_N + 8;
    const cool = Array.from({ length: 4 }, (_, i) => paletteAt(TOP_N + i, count));
    const warm = Array.from({ length: 4 }, (_, i) => paletteAt(TOP_N + 4 + i, count));
    expect(cool[0]).toEqual(TAIL_COOL_RAMP[0]);
    expect(cool[3]).toEqual(TAIL_COOL_RAMP[2]);
    expect(cool[1].line).toBe(mixInk(TAIL_COOL_RAMP[0].line, TAIL_COOL_RAMP[1].line, 2 / 3));
    expect(cool[2].bar).toBe(mixInk(TAIL_COOL_RAMP[1].bar, TAIL_COOL_RAMP[2].bar, 1 / 3));
    expect(warm[0]).toEqual(TAIL_WARM_RAMP[0]);
    expect(warm[3]).toEqual(TAIL_WARM_RAMP[2]);
    expect(warm[1].line).not.toBe(TAIL_WARM_RAMP[0].line);
    expect(warm[2].bar).not.toBe(TAIL_WARM_RAMP[2].bar);
    expect(sampleRamp(TAIL_WARM_RAMP, 1, 4).line).toBe(warm[1].line);
    // 单阶/两阶不插值，直接给锚点。
    expect(sampleRamp(TAIL_COOL_RAMP, 1, 2)).toEqual(TAIL_COOL_RAMP[1]);
  });
});

describe("trend-geometry 柱基元与数据守恒", () => {
  it("5. A=[5,0]、B=[0,3]、C=[2,2]：桶净量 [7,5]，柱净和守恒，不按峰值相加", () => {
    const values = [input("A", [5, 0]), input("B", [0, 3]), input("C", [2, 2])];
    const bounds = signedStackBounds(values, 2);
    expect(bounds).toEqual({ min: 0, max: 7 });
    const columns = buildBarColumns({
      series: values,
      bucketCount: 2,
      x: [100, 300],
      width: 72,
      y,
    });
    expect(columns.map((c) => c.net)).toEqual([7, 5]);
    // 柱段带符号求和 === 桶净量（不拿柱高或正和冒充净值）。
    for (let i = 0; i < columns.length; i += 1) {
      expect(columns[i].segments.reduce((sum, s) => sum + s.value, 0)).toBe(columns[i].net);
      expect(columns[i].positiveTop).toBe([7, 5][i]);
      expect(columns[i].negativeBottom).toBe(0);
    }
  });

  it("6. 负值从零轴分向堆积：正段向上、负段向下，段高 = 坐标差绝对值", () => {
    const values = [input("pos", [5, 6]), input("neg", [-2, -3])];
    const bounds = signedStackBounds(values, 2);
    expect(bounds).toEqual({ min: -3, max: 6 });
    const columns = buildBarColumns({
      series: values,
      bucketCount: 2,
      x: [100, 300],
      width: 72,
      y,
    });
    const first = columns[0];
    expect(first.positiveTop).toBe(5);
    expect(first.negativeBottom).toBe(-2);
    expect(first.net).toBe(3);
    expect(first.segments.map((s) => s.direction)).toEqual([1, -1]);
    const pos = first.segments[0];
    const neg = first.segments[1];
    expect(pos.yStart).toBe(zeroY);
    expect(pos.yEnd).toBe(50);
    expect(pos.height).toBe(50);
    expect(neg.yStart).toBe(zeroY);
    expect(neg.yEnd).toBe(120);
    expect(neg.height).toBe(20);
    // 零轴两侧各自累计，不因负段把正段下缘拉低。
    expect(pos.lower).toBe(0);
    expect(pos.upper).toBe(5);
    expect(neg.lower).toBe(0);
    expect(neg.upper).toBe(-2);
  });

  it("7. 折叠 Other 尾部 +4/-4 拆两条同灰段；展开前后槽、轴、外沿、净量不变", () => {
    const top = [0, 1, 2, 3, 4].map((i) => input(`t${i}`, [10, 10]));
    // 同桶内 +4/-4 相抵：净值 0，但灰段仍拆两条（正向 4、负向 -4）。
    const foldedTail = input("usage:other", [0, 0], OTHER_COLOR_PAIR.bar, true, {
      positive: [4, 0],
      negative: [-4, 0],
    });
    const expandedTail = [input("tail-pos", [4, 0]), input("tail-neg", [-4, 0])];
    const folded = buildBarColumns({
      series: [...top, foldedTail],
      bucketCount: 2,
      x: [100, 300],
      width: 72,
      y,
    });
    const expanded = buildBarColumns({
      series: [...top, ...expandedTail],
      bucketCount: 2,
      x: [100, 300],
      width: 72,
      y,
    });
    expect(signedStackBounds([...top, foldedTail], 2)).toEqual(
      signedStackBounds([...top, ...expandedTail], 2)
    );
    for (let i = 0; i < 2; i += 1) {
      expect(folded[i].x).toBe(expanded[i].x);
      expect(folded[i].net).toBe(expanded[i].net);
      expect(folded[i].positiveTop).toBe(expanded[i].positiveTop);
      expect(folded[i].negativeBottom).toBe(expanded[i].negativeBottom);
    }
    // 同桶 +4/-4 必须拆两条同灰段（净值仍为 0，不用正和冒充净值）。
    const otherSegments = folded[0].segments.filter((s) => s.isOther);
    expect(otherSegments).toHaveLength(2);
    expect(otherSegments.map((s) => s.direction)).toEqual([1, -1]);
    expect(otherSegments.map((s) => s.color)).toEqual([OTHER_COLOR_PAIR.bar, OTHER_COLOR_PAIR.bar]);
    expect(otherSegments.map((s) => s.value)).toEqual([4, -4]);
  });

  it("9. [修复] 段内沿坐标：每段 y 从 y(lower) 到 y(upper)，两段相接不重叠（正负皆锁）", () => {
    // A5 + C2 两段（同向相叠）此前都从 y(0)=100 起，造成覆盖；现在 A 占 [50,100]、C 占 [30,50]。
    const columns = buildBarColumns({
      series: [input("A", [5]), input("C", [2])],
      bucketCount: 1,
      x: [100],
      width: 72,
      y,
    });
    const [a, c] = columns[0].segments;
    expect(a.yStart).toBe(100);
    expect(a.yEnd).toBe(50);
    expect(c.yStart).toBe(50);
    expect(c.yEnd).toBe(30);
    expect(a.height + c.height).toBe(70);
    // 两段同向接续：前一段上缘 === 后一段下缘，无面积重叠。
    expect(a.yEnd).toBe(c.yStart);
    expect(a.upper).toBe(c.lower);

    // 负向同样锁定：A=-5、C=-2 ⇒ 段占 [100,150]、[150,170]。
    const neg = buildBarColumns({
      series: [input("A", [-5]), input("C", [-2])],
      bucketCount: 1,
      x: [100],
      width: 72,
      y,
    });
    const [na, nc] = neg[0].segments;
    expect(na.yStart).toBe(100);
    expect(na.yEnd).toBe(150);
    expect(nc.yStart).toBe(150);
    expect(nc.yEnd).toBe(170);
    expect(na.yEnd).toBe(nc.yStart);

    // 正负混合：正 [50,100]、负 [100,120]，零轴是共用起点，不相互覆盖。
    const mixed = buildBarColumns({
      series: [input("A", [5]), input("B", [-2])],
      bucketCount: 1,
      x: [100],
      width: 72,
      y,
    });
    expect(mixed[0].segments.map((s) => [s.yStart, s.yEnd])).toEqual([
      [100, 50],
      [100, 120],
    ]);
  });

  it("10. [修复] 尾部柱色走冷暖坡真色，不再循环第六=红/接受 var 插值", () => {
    const count = 9;
    const tail = Array.from({ length: 4 }, (_, i) => paletteAt(TOP_N + i, count));
    expect(tail.map((pair) => pair.bar)).toEqual(["#979eda", "#a89ac9", "#d58eaa", "#e7a2a2"]);
    // 第六名柱面色必须是冷坡首色，不是前五循环的鲜红 #de667b。
    expect(tail[0].bar).not.toBe(TREND_PALETTE[0].bar);
    // 真实 hex 可被解析（不接受 'var(--...)' 直接进 mixInk 得到 NaN）。
    for (const pair of tail) expect(pair.bar).toMatch(/^#[0-9a-f]{6}$/i);
    // 超单侧三色插值仍给真实 hex（不是 NaN）。
    const long = Array.from({ length: 8 }, (_, i) => paletteAt(TOP_N + i, TOP_N + 8));
    for (const pair of long) {
      expect(pair.line).toMatch(/^#[0-9a-f]{6}$/i);
      expect(pair.bar).toMatch(/^#[0-9a-f]{6}$/i);
    }
  });

  it("11. [修复] 等宽槽中心与首末不越界：柱/刻度/命中/光标同一中心", () => {
    const width = 880;
    const pad = { l: 58, r: 20 };
    const inner = width - pad.l - pad.r;
    const n = 3;
    const slot = inner / n;
    const centers = equalSlotCenters(n, pad.l, width - pad.r);
    // 首末柱半宽受边界约束（chart 传入 edge），不是全用 slot*0.66。
    const barWidth = barWidthOf(slot, n, {
      left: centers[0] - pad.l,
      right: width - pad.r - centers[centers.length - 1],
    });
    const columns = buildBarColumns({
      series: [input("a", [1, 1, 1])],
      bucketCount: n,
      x: centers,
      width: barWidth,
      y,
    });
    columns.forEach((column, i) => {
      expect(column.x).toBe(centers[i]);
      expect(column.left + column.width / 2).toBeCloseTo(centers[i], 6);
      // 柱矩形不越过绘图区边界。
      expect(column.left).toBeGreaterThanOrEqual(pad.l - 0.001);
      expect(column.left + column.width).toBeLessThanOrEqual(width - pad.r + 0.001);
    });
    // 单桶也居中且不越界。
    const one = barWidthOf(inner, 1);
    const singleCol = buildBarColumns({
      series: [input("a", [1])],
      bucketCount: 1,
      x: [pad.l + inner / 2],
      width: one,
      y,
    })[0];
    expect(singleCol.left + singleCol.width / 2).toBeCloseTo(pad.l + inner / 2, 6);
    expect(singleCol.left).toBeGreaterThanOrEqual(pad.l - 0.001);
  });

  it("8. 单桶 / 空窗 / 全负 / 真实零 / 细白分隔：几何有限且零值不造高度", () => {
    const single = buildBarColumns({
      series: [input("a", [4])],
      bucketCount: 1,
      x: [100],
      width: 72,
      y,
    });
    expect(single).toHaveLength(1);
    expect(single[0].segments[0].height).toBe(40);

    expect(signedStackBounds([], 0)).toEqual({ min: 0, max: 0 });
    expect(buildBarColumns({ series: [], bucketCount: 0, x: [], width: 72, y })).toEqual([]);

    const allNegative = [input("a", [-4, -6]), input("b", [-1, -2])];
    expect(signedStackBounds(allNegative, 2)).toEqual({ min: -8, max: 0 });
    const negColumns = buildBarColumns({
      series: allNegative,
      bucketCount: 2,
      x: [100, 300],
      width: 72,
      y,
    });
    expect(negColumns[0].net).toBe(-5);
    expect(negColumns[1].negativeBottom).toBe(-8);

    const withZero = buildBarColumns({
      series: [input("a", [5, 0]), input("b", [2, 3])],
      bucketCount: 2,
      x: [100, 300],
      width: 72,
      y,
    });
    expect(withZero[0].segments).toHaveLength(2);
    // 第二段的细白分隔落在自己的下缘 y(5)（= 前一段上缘），段间不重叠。
    expect(withZero[0].segments[1].separatorY).toBe(y(5));
    // 每桶首段不画分隔（细白线只在段与段之间）。
    expect(withZero[1].segments[0].separatorY).toBeNull();
    // 槽宽有上限、单桶不越界。
    expect(barWidthOf(798, 2)).toBeLessThanOrEqual(72);
    expect(barWidthOf(798, 100)).toBeGreaterThan(0);
  });
});
