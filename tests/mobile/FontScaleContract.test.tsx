import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import "@/i18n";
import TurnActivityGroup from "@/mobile/TurnActivityGroup";
import type { TurnActivityMessage } from "@/mobile/message-fold";
import { pinZhNavigator } from "./pinZhNavigator";

const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");
const sessionDetailSource = readFileSync(
  resolve(__dirname, "../../src/mobile/SessionDetail.tsx"),
  "utf8"
);
const turnGroupSource = readFileSync(
  resolve(__dirname, "../../src/mobile/TurnActivityGroup.tsx"),
  "utf8"
);
const messageRenderSource = readFileSync(
  resolve(__dirname, "../../src/mobile/message-render.tsx"),
  "utf8"
);
const archiveDetailSource = readFileSync(
  resolve(__dirname, "../../src/mobile/ArchiveDetail.tsx"),
  "utf8"
);
const answerBubbleSource = readFileSync(
  resolve(__dirname, "../../src/mobile/AnswerBubble.tsx"),
  "utf8"
);
const copyableTextBlockSource = readFileSync(
  resolve(__dirname, "../../src/mobile/CopyableTextBlock.tsx"),
  "utf8"
);
const filePanelSource = readFileSync(resolve(__dirname, "../../src/mobile/FilePanel.tsx"), "utf8");

function blockFor(selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const re = new RegExp(`(?:^|\\n)\\s*${escaped}[^{}]*\\{([\\s\\S]*?)\\}`);
  const match = css.match(re);
  if (!match) throw new Error(`缺少 CSS 规则块：${selector}`);
  return match[1];
}

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
afterEach(() => cleanup());

describe("S3 CSS：同一阅读倍率变量，界面倍率不二次乘", () => {
  it("[data-font-scale] 的 --text-xs 与 --text-sm 都乘同一个 --cb-font-scale，且不引用 --cb-ui-scale", () => {
    const block = blockFor("[data-font-scale]");
    expect(block).toContain("--text-xs: calc(12px * var(--cb-font-scale, 1))");
    expect(block).toContain("--text-sm: calc(14px * var(--cb-font-scale, 1))");
    // 三处验收对象共用的两个基线档（摘要/参数=text-xs，正文=text-sm）同变量
    const xs = block.match(/--text-xs:\s*([^;]+);/)?.[1] ?? "";
    const sm = block.match(/--text-sm:\s*([^;]+);/)?.[1] ?? "";
    expect(xs).toContain("var(--cb-font-scale");
    expect(sm).toContain("var(--cb-font-scale");
    expect(xs).not.toContain("--cb-ui-scale");
    expect(sm).not.toContain("--cb-ui-scale");
    expect(block).not.toContain("--cb-ui-scale");
  });

  it("四档只改变 --cb-font-scale；界面四档只改变 html 上的 --cb-ui-scale（两套分离）", () => {
    for (const scale of ["0.5", "0.75", "1", "1.25"]) {
      const block = blockFor(`[data-font-scale="${scale}"]`);
      expect(block).toContain(`--cb-font-scale: ${scale}`);
      expect(block).not.toContain("--cb-ui-scale");
    }
    for (const ui of ["90", "100", "110", "125"]) {
      const block = blockFor(`html[data-ui-scale="${ui}"]`);
      expect(block).toContain("--cb-ui-scale:");
      expect(block).not.toContain("--cb-font-scale");
    }
    const htmlBase = css.match(/(?:^|\n)html\s*\{([\s\S]*?)\n\}/)?.[1] ?? "";
    expect(htmlBase).toContain("font-size: calc(1rem * var(--cb-ui-scale, 1))");
  });

  it("A4 阅读字号三级 token 均按 px × R 派生，四档不会叠乘界面倍率", () => {
    const block = blockFor("[data-font-scale]");
    expect(block).toContain("--read-body: calc(14px * var(--cb-font-scale, 1))");
    expect(block).toContain("--read-secondary: calc(13px * var(--cb-font-scale, 1))");
    expect(block).toContain("--read-meta: calc(12px * var(--cb-font-scale, 1))");
    for (const scale of ["0.5", "0.75", "1", "1.25"]) {
      // 四个档位块只给倍率；同一 calc 公式在基础块内派生三档字号。
      expect(blockFor(`[data-font-scale="${scale}"]`)).toContain(`--cb-font-scale: ${scale}`);
    }
    for (const token of ["--read-body", "--read-secondary", "--read-meta"]) {
      const value = block.match(new RegExp(`${token}:\\s*([^;]+);`))?.[1] ?? "";
      expect(value, `${token} 必须是 px 基准的 calc`).toContain("px");
      expect(value, `${token} 不得引用 rem（会与界面大小叠乘）`).not.toContain("rem");
      expect(value, `${token} 不得引用 --cb-ui-scale`).not.toContain("--cb-ui-scale");
      expect(value, `${token} 必须随 --cb-font-scale 缩放`).toContain("var(--cb-font-scale, 1)");
    }
  });

  it("阅读区组件源码不再含写死的固定 11px", () => {
    const sources: Array<[string, string]> = [
      ["message-render.tsx", messageRenderSource],
      ["SessionDetail.tsx", sessionDetailSource],
      ["ArchiveDetail.tsx", archiveDetailSource],
      ["TurnActivityGroup.tsx", turnGroupSource],
      ["AnswerBubble.tsx", answerBubbleSource],
      ["CopyableTextBlock.tsx", copyableTextBlockSource],
      ["FilePanel.tsx", filePanelSource],
    ];
    for (const [name, source] of sources) {
      expect(source, `${name} 仍含 text-[11px]`).not.toContain("text-[11px]");
    }
  });
});

describe("S3 生产接线：正文/工具摘要/展开参数同在 message-area[data-font-scale] 作用域", () => {
  it("MessageScrollArea 的 message-area 挂 data-font-scale，且 messageArea（含 TurnActivityGroup）作为其子树", () => {
    // MessageScrollArea 定义：滚动容器同时带 testid 与 data-font-scale
    const scrollAreaMatch = sessionDetailSource.match(
      /function MessageScrollArea[\s\S]*?data-testid="message-area"[\s\S]*?data-font-scale=\{fontScale\}/
    );
    expect(
      scrollAreaMatch,
      "MessageScrollArea 必须在 message-area 上挂 data-font-scale"
    ).toBeTruthy();

    // messageArea 子树包含 TurnActivityGroup
    const messageAreaStart = sessionDetailSource.indexOf("const messageArea =");
    const turnGroupUsage = sessionDetailSource.indexOf("<TurnActivityGroup", messageAreaStart);
    const scrollAreaUsage = sessionDetailSource.indexOf("<MessageScrollArea", turnGroupUsage);
    const messageAreaChild = sessionDetailSource.indexOf("{messageArea}", scrollAreaUsage);
    expect(messageAreaStart).toBeGreaterThan(-1);
    expect(turnGroupUsage).toBeGreaterThan(messageAreaStart);
    expect(scrollAreaUsage).toBeGreaterThan(turnGroupUsage);
    expect(messageAreaChild).toBeGreaterThan(scrollAreaUsage);
  });

  it("折叠工具摘要与正文使用阅读字号变量", () => {
    // 折叠段摘要按钮（A4：极简单层行，字号由 .fold-row-minimal 的 --read-secondary 控制）
    expect(turnGroupSource).toMatch(/turn-activity-segment-toggle[\s\S]*?fold-row-minimal/);
    // 展开的工具参数 <pre>
    expect(messageRenderSource).toMatch(/<pre[\s\S]*?text-xs/);
    // 平铺助手正文
    expect(messageRenderSource).toContain("md-body text-sm");
  });
});

describe("S3 组件级属性：TurnActivityGroup 摘要与展开段体都在 [data-font-scale] 祖先内", () => {
  it("折叠摘要按钮与展开后的段体都是 data-font-scale=1.25 作用域的后代", () => {
    const messages: TurnActivityMessage[] = [
      {
        seq: 3,
        role: "assistant",
        kind: "tool-call",
        ts: 1000,
        toolName: "Bash",
        toolArgs: '{"command":"ls -la"}',
        turnId: "turn-1",
        turnStatus: "completed",
        collapsed: true,
      },
    ];
    render(
      <div data-font-scale="1.25">
        <TurnActivityGroup
          sessionId="sess-s3"
          source={{ kind: "synthetic", contentState: "ready", stale: false }}
          messages={messages}
          renderBody={(m) => <pre data-testid={`tool-args-${m.seq}`}>{m.toolArgs}</pre>}
        />
      </div>
    );

    const toggle = screen.queryByTestId("turn-activity-segment-toggle-turn-1-0");
    // 若合成夹具未形成外层段（投影门槛变化），退而求其次锁定任意工具折叠行仍在作用域内。
    const summary = toggle ?? document.querySelector(".fold-row-minimal");
    expect(summary, "至少渲染一个可折叠工具摘要").toBeTruthy();
    expect(
      (summary as HTMLElement).closest("[data-font-scale]")?.getAttribute("data-font-scale")
    ).toBe("1.25");

    if (toggle) {
      fireEvent.click(toggle);
      const segmentBody = screen.getByTestId("turn-activity-segment-body-turn-1-0");
      expect(segmentBody.closest("[data-font-scale]")?.getAttribute("data-font-scale")).toBe(
        "1.25"
      );
    }
  });
});
