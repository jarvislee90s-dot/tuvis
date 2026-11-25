// T02 · 对话排版、计划和可复制内容块（2026-11-25）
//
// 契约（task-2-brief 逐条）：
// - 显式 `prompt` fence = 提示词块；其余 fence = 代码块；普通段落保持普通正文；
// - 复制输入只用块自身的 `text`，不裁剪、不拼标题、不转 HTML；
// - 复制成功就近显示 role="status"，失败给出可见提示且原文仍可选中；
// - 计划卡保留标题/步骤，并提供计划正文的复制入口；
// - 代码/表格在各自区域内横向滚动；jsdom 无布局引擎，320px 用例断言局部
//   `overflow-x-auto` 容器契约（真实 scrollWidth 需浏览器手工验收，报告已申报）。
import {
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { CopyableTextBlock } from "@/mobile/CopyableTextBlock";
import type { SessionMessage } from "@/mobile/api";
import { useMessageRenderers } from "@/mobile/message-render";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
let writeText: ReturnType<typeof vi.fn>;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(() => {
  writeText = vi.fn(async () => {});
  Object.defineProperty(window.navigator, "clipboard", {
    value: { writeText },
    configurable: true,
  });
});

afterEach(() => {
  cleanup();
  Reflect.deleteProperty(window.navigator, "clipboard");
});

function renderers() {
  return renderHook(() => useMessageRenderers({ openFile: vi.fn(), files: new Set() }));
}

function msg(over: Partial<SessionMessage> & Pick<SessionMessage, "seq" | "kind" | "content">) {
  return {
    role: over.kind === "user" ? "user" : "assistant",
    ts: 1000,
    collapsed: false,
    ...over,
  } satisfies SessionMessage;
}

describe("CopyableTextBlock", () => {
  it("提示词逐字复制：空格、中文、首尾换行都不裁剪", async () => {
    const text = "第一步\n  第二步\n";
    render(<CopyableTextBlock kind="prompt" text={text} />);

    // 原文逐字进入 <pre>，复制输入完全等于 text
    expect(screen.getByTestId("copy-block-text").textContent).toBe(text);

    fireEvent.click(screen.getByRole("button", { name: "复制提示词" }));

    await waitFor(() => expect(writeText).toHaveBeenCalledWith(text));
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(await screen.findByRole("status")).toHaveTextContent("已复制");
  });

  it("剪贴板拒绝写入：显示可见失败提示，原文仍保留可选中", async () => {
    const text = "需要手工复制的提示词\n";
    writeText.mockRejectedValueOnce(new Error("clipboard denied"));
    render(<CopyableTextBlock kind="prompt" text={text} />);

    fireEvent.click(screen.getByRole("button", { name: "复制提示词" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("复制失败，请手动选择文本");
    // 失败时绝不隐藏原文（用户仍可手动选择）
    expect(screen.getByTestId("copy-block-text").textContent).toBe(text);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("剪贴板不可用：同样给出可见失败提示，不伪造成功", async () => {
    Reflect.deleteProperty(window.navigator, "clipboard");
    render(<CopyableTextBlock kind="code" text={"const x = 1;"} />);

    fireEvent.click(screen.getByRole("button", { name: "复制代码" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("复制失败，请手动选择文本");
    expect(writeText).not.toHaveBeenCalled();
    expect(screen.getByTestId("copy-block-text").textContent).toBe("const x = 1;");
  });
});

describe("Markdown 正文接入", () => {
  it("普通段落与行内代码不会转成代码/提示词块", () => {
    const { result } = renderers();
    const { container } = render(
      result.current.renderMarkdown("这是普通段落，含 `inline code`。\n\n第二段正文。")
    );

    expect(container.querySelector('[data-testid="copy-block"]')).toBeNull();
    expect(container.querySelector("pre")).toBeNull();
    expect(container.querySelector("p")?.textContent).toContain("这是普通段落");
  });

  it("代码 fence 与 prompt fence 各自成块，文本逐字保留", async () => {
    const { result } = renderers();
    const { container } = render(
      result.current.renderMarkdown(
        "```ts\nconst answer = 42;\n```\n\n```prompt\n第一步\n  第二步\n```"
      )
    );

    const blocks = container.querySelectorAll<HTMLElement>('[data-testid="copy-block"]');
    expect(blocks).toHaveLength(2);
    expect(blocks[0].dataset.kind).toBe("code");
    expect(blocks[1].dataset.kind).toBe("prompt");

    // ReactMarkdown 的代码节点带一个语法性尾换行；复制输入按渲染文本原样传递
    const codePre = blocks[0].querySelector("pre");
    expect(codePre?.textContent).toBe("const answer = 42;\n");
    expect(codePre?.className).toContain("overflow-x-auto");
    expect(codePre?.style.fontFamily).toContain("var(--font-mono)");

    const promptPre = blocks[1].querySelector("pre");
    expect(promptPre?.textContent).toBe("第一步\n  第二步\n");
    expect(promptPre?.className).toContain("whitespace-pre-wrap");
    expect(promptPre?.style.fontFamily).toContain("var(--font-ui)");

    fireEvent.click(within(blocks[0]).getByRole("button", { name: "复制代码" }));
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("const answer = 42;\n"));

    fireEvent.click(within(blocks[1]).getByRole("button", { name: "复制提示词" }));
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("第一步\n  第二步\n"));
  });

  it("结构化计划保留标题/步骤，复制正文仅取计划文本", async () => {
    const plan = "## 实施步骤\n\n1. 第一步\n2. 第二步";
    const { result } = renderers();
    const { container } = render(
      <>{result.current.renderBody(msg({ seq: 7, kind: "plan", content: plan }))}</>
    );

    const card = within(container).getByTestId("plan-7");
    expect(within(card).getByRole("heading", { level: 2, name: "实施步骤" })).toBeInTheDocument();
    expect(card.textContent).toContain("第一步");
    expect(card.textContent).toContain("第二步");

    fireEvent.click(within(card).getByRole("button", { name: "复制计划" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(plan));
  });

  it("旧计划工具参数升格同样保留计划正文与复制入口", async () => {
    const plan = "## 旧计划\n\n- 步骤 A\n- 步骤 B";
    const { result } = renderers();
    const { container } = render(
      <>
        {result.current.renderBody(
          msg({
            seq: 8,
            kind: "tool-call",
            content: "",
            toolName: "ExitPlanMode",
            toolArgs: JSON.stringify({ plan }),
          })
        )}
      </>
    );

    expect(container.textContent).toContain("步骤 A");
    fireEvent.click(within(container).getByRole("button", { name: "复制计划" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(plan));
  });

  it("不受信 HTML 不生成可执行节点（正文与代码块中的 script 都保持文本）", () => {
    const { result } = renderers();
    const payload =
      "正文 <script>window.__tuvis_injected = true</script>\n\n" +
      "```html\n<script>window.__tuvis_injected = true</script>\n```";
    const { container } = render(result.current.renderMarkdown(payload));

    expect(container.querySelector("script")).toBeNull();
    expect((window as unknown as { __tuvis_injected?: boolean }).__tuvis_injected).toBeUndefined();
    const block = container.querySelector<HTMLElement>('[data-testid="copy-block"]');
    expect(block?.dataset.kind).toBe("code");
    expect(block?.querySelector("pre")?.textContent).toContain(
      "<script>window.__tuvis_injected = true</script>"
    );
  });
});

describe("窄屏滚动契约（320px）", () => {
  it("长表与长代码各自有局部 overflow-x-auto 容器，不依赖页面横向滚动", () => {
    const longLine = "x".repeat(320);
    const { result } = renderers();
    const { container } = render(
      <div style={{ width: 320 }}>
        {result.current.renderMarkdown(
          `| 列一 | 列二 |\n| --- | --- |\n| ${longLine} | 值 |\n\n\`\`\`ts\n${longLine}\n\`\`\``
        )}
      </div>
    );

    // jsdom 没有真实布局（scrollWidth 恒为 0）；此处按 brief 允许的口径断言
    // 局部滚动容器存在，真实 320px 溢出验收需浏览器手工执行。
    const tableScroll = container.querySelector<HTMLElement>(
      '[data-testid="markdown-table-scroll"]'
    );
    expect(tableScroll).not.toBeNull();
    expect(tableScroll?.className).toContain("max-w-full");
    expect(tableScroll?.className).toContain("overflow-x-auto");

    const codePre = container.querySelector<HTMLElement>('[data-testid="copy-block"] pre');
    expect(codePre).not.toBeNull();
    expect(codePre?.className).toContain("max-w-full");
    expect(codePre?.className).toContain("overflow-x-auto");
  });
});

describe("消息流集成", () => {
  it("prompt/code fence 成块，普通 assistant 文本保持普通段落", () => {
    const messages: SessionMessage[] = [
      msg({ seq: 1, kind: "assistant", content: "普通说明文字，保持纯段落。" }),
      msg({ seq: 2, kind: "assistant", content: "```prompt\n第一步\n  第二步\n```" }),
      msg({ seq: 3, kind: "assistant", content: "```ts\nconst x = 1;\n```" }),
    ];
    const { result } = renderers();
    const { container } = render(
      <div>
        {messages.map((message) => (
          <div key={message.seq}>{result.current.renderBody(message)}</div>
        ))}
      </div>
    );

    const blocks = container.querySelectorAll<HTMLElement>('[data-testid="copy-block"]');
    expect(blocks).toHaveLength(2);
    expect(blocks[0].dataset.kind).toBe("prompt");
    expect(blocks[1].dataset.kind).toBe("code");

    // 普通 assistant 正文没有被误判为块
    expect(container.textContent).toContain("普通说明文字");
    expect(container.querySelectorAll("p")).toHaveLength(1);
  });
});

// i18n 键存在性（防止新增文案漏到英文侧）
describe("T02 文案键", () => {
  it("中英文都具备复制相关键且非空", () => {
    const keys = [
      "mobile.msgRender.copy",
      "mobile.msgRender.copyPrompt",
      "mobile.msgRender.copyCode",
      "mobile.msgRender.copyPlan",
      "mobile.msgRender.copied",
      "mobile.msgRender.copyFailed",
      "mobile.msgRender.promptLabel",
      "mobile.msgRender.codeLabel",
      "mobile.msgRender.plainLabel",
      "mobile.msgRender.tableRegion",
    ];
    for (const key of keys) {
      expect(i18n.t(key, { lng: "zh" })).not.toBe(key);
      expect(i18n.t(key, { lng: "en" })).not.toBe(key);
    }
  });
});
