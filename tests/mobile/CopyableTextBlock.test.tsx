// T02 · 对话排版、计划和可复制内容块（2026-11-25）
//
// 契约（task-2-brief 逐条）：
// - 显式 `prompt` fence = 提示词块；其余 fence = 代码块；普通段落保持普通正文；
// - 复制输入只用块自身的 `text`，不裁剪、不拼标题、不转 HTML；
// - 复制成功就近显示 role="status"，失败给出可见提示且原文仍可选中；
// - 计划卡保留标题/步骤，并提供计划正文的复制入口；
// - 代码/表格在各自区域内横向滚动；jsdom 无布局引擎，320px 用例断言局部
//   `overflow-x-auto` 容器契约（真实 scrollWidth 需浏览器手工验收，报告已申报）。
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  act,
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

const mobileCss = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");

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
    expect(screen.getByTestId("copy-icon")).toBeTruthy();
    expect(screen.queryByTestId("copy-check")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /^复制提示词/ }));

    await waitFor(() => expect(writeText).toHaveBeenCalledWith(text));
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(await screen.findByRole("status")).toHaveTextContent("已复制");
    expect(screen.getByTestId("copy-check")).toBeTruthy();
    expect(screen.queryByTestId("copy-icon")).toBeNull();
  });

  it("剪贴板拒绝写入：显示可见失败提示，原文仍保留可选中", async () => {
    const text = "需要手工复制的提示词\n";
    writeText.mockRejectedValueOnce(new Error("clipboard denied"));
    render(<CopyableTextBlock kind="prompt" text={text} />);

    fireEvent.click(screen.getByRole("button", { name: /^复制提示词/ }));

    expect(await screen.findByRole("alert")).toHaveTextContent("复制失败，请手动选择文本");
    // 失败时绝不隐藏原文（用户仍可手动选择）
    expect(screen.getByTestId("copy-block-text").textContent).toBe(text);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("剪贴板不可用：同样给出可见失败提示，不伪造成功", async () => {
    Reflect.deleteProperty(window.navigator, "clipboard");
    render(<CopyableTextBlock kind="code" text={"const x = 1;"} />);

    fireEvent.click(screen.getByRole("button", { name: /^复制代码/ }));

    expect(await screen.findByRole("alert")).toHaveTextContent("复制失败，请手动选择文本");
    expect(writeText).not.toHaveBeenCalled();
    expect(screen.getByTestId("copy-block-text").textContent).toBe("const x = 1;");
  });

  it("局域网 HTTP 无剪贴板 API 时复制原文并恢复焦点", async () => {
    Reflect.deleteProperty(window.navigator, "clipboard");
    const original = Object.getOwnPropertyDescriptor(document, "execCommand");
    const text = '  中文 "原文"\n第二行  ';
    const exec = vi.fn(() => {
      const selected = document.activeElement as HTMLTextAreaElement;
      expect(selected.tagName).toBe("TEXTAREA");
      expect(selected.value.slice(selected.selectionStart, selected.selectionEnd)).toBe(text);
      return true;
    });
    Object.defineProperty(document, "execCommand", { configurable: true, value: exec });
    try {
      render(<CopyableTextBlock kind="code" text={text} />);
      const button = screen.getByRole("button", { name: /^复制代码/ });
      button.focus();
      fireEvent.click(button);
      expect(exec).toHaveBeenCalledWith("copy");
      expect(await screen.findByRole("status")).toHaveTextContent("已复制");
      expect(document.activeElement).toBe(button);
      expect(document.querySelector("textarea")).toBeNull();
    } finally {
      if (original) Object.defineProperty(document, "execCommand", original);
      else Reflect.deleteProperty(document, "execCommand");
    }
  });

  it("plain 块直接可用，title 覆盖块标题并进入复制按钮可访问名称", async () => {
    const text = "普通文本\n第二行";
    render(<CopyableTextBlock kind="plain" title="安装步骤" text={text} />);

    expect(screen.getByTestId("copy-block")).toHaveAttribute("data-kind", "plain");
    expect(screen.getByTestId("copy-block-title")).toHaveTextContent("安装步骤");
    expect(screen.getByTestId("copy-block-text").textContent).toBe(text);

    const button = screen.getByTestId("copy-button");
    expect(button).toHaveAttribute("aria-label", "复制: 安装步骤");
    fireEvent.click(button);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(text));
  });

  it("同类多个块的可访问名称含首行，彼此可区分", () => {
    render(
      <>
        <CopyableTextBlock kind="prompt" text={"第一段提示词\n正文"} />
        <CopyableTextBlock kind="prompt" text={"另一段提示词\n正文"} />
      </>
    );

    const buttons = screen.getAllByTestId("copy-button");
    expect(buttons[0]).toHaveAttribute("aria-label", "复制提示词: 第一段提示词");
    expect(buttons[1]).toHaveAttribute("aria-label", "复制提示词: 另一段提示词");
  });

  it("成功提示约 2 秒后自动收起；失败提示保持可见", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const { unmount } = render(<CopyableTextBlock kind="plain" text="成功文本" />);
      fireEvent.click(screen.getByTestId("copy-button"));
      expect(await screen.findByRole("status")).toHaveTextContent("已复制");

      await act(async () => {
        await vi.advanceTimersByTimeAsync(1000);
      });
      expect(screen.queryByRole("status")).not.toBeNull();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1100);
      });
      expect(screen.queryByRole("status")).toBeNull();
      unmount();
    } finally {
      vi.useRealTimers();
    }

    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      writeText.mockRejectedValueOnce(new Error("clipboard denied"));
      render(<CopyableTextBlock kind="plain" text="失败文本" />);
      fireEvent.click(screen.getByTestId("copy-button"));
      expect(await screen.findByRole("alert")).toHaveTextContent("复制失败，请手动选择文本");

      // 失败提示不自动消失：长于成功提示的 2s 仍应可见
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5000);
      });
      expect(screen.queryByRole("alert")).toHaveTextContent("复制失败，请手动选择文本");
    } finally {
      vi.useRealTimers();
    }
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

    // ReactMarkdown 的代码节点带一个语法性尾换行；复制输入按渲染文本原样传递。
    // 代码块显示 rehype-highlight 的 span（词法颜色恢复），但 textContent 与复制文本一致。
    const codePre = blocks[0].querySelector("pre");
    expect(blocks[0].querySelector(".hljs-keyword")).not.toBeNull();
    expect(codePre?.textContent).toBe("const answer = 42;\n");
    expect(codePre?.className).toContain("overflow-x-auto");
    expect(codePre?.className).toContain("text-sm");
    expect(codePre?.style.fontFamily).toContain("var(--font-mono)");

    // 提示词块保持纯文本：不渲染任何高亮 span
    const promptPre = blocks[1].querySelector("pre");
    expect(promptPre?.querySelector("span")).toBeNull();
    expect(promptPre?.textContent).toBe("第一步\n  第二步\n");
    expect(promptPre?.className).toContain("whitespace-pre-wrap");
    expect(promptPre?.style.fontFamily).toContain("var(--font-ui)");

    fireEvent.click(within(blocks[0]).getByRole("button", { name: /^复制代码/ }));
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith(codePre?.textContent));

    fireEvent.click(within(blocks[1]).getByRole("button", { name: /^复制提示词/ }));
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("第一步\n  第二步\n"));
  });

  it("无语言 fence、缩进代码与大写 Prompt 都按代码块处理（仅小写 prompt 是提示词）", () => {
    const { result } = renderers();
    const { container } = render(
      result.current.renderMarkdown(
        "```\nplain fence\n```\n\n    indented code\n\n```Prompt\n大写 Prompt\n```"
      )
    );

    const blocks = container.querySelectorAll<HTMLElement>('[data-testid="copy-block"]');
    expect(blocks).toHaveLength(3);
    for (const block of blocks) {
      expect(block.dataset.kind).toBe("code");
    }
    expect(blocks[0].querySelector("pre")?.textContent).toBe("plain fence\n");
    expect(blocks[1].querySelector("pre")?.textContent).toBe("indented code\n");
    expect(blocks[2].querySelector("pre")?.textContent).toBe("大写 Prompt\n");
  });

  it("表格包裹层带 region/tabIndex/行号 aria-label 与 T01 焦点环类", () => {
    const { result } = renderers();
    const { container } = render(
      result.current.renderMarkdown("| 列一 | 列二 |\n| --- | --- |\n| 1 | 2 |")
    );

    const wrapper = within(container).getByTestId("markdown-table-scroll");
    expect(wrapper).toHaveAttribute("role", "region");
    expect(wrapper).toHaveAttribute("tabindex", "0");
    expect(wrapper).toHaveAttribute("aria-label", "第 1 行表格，可横向滚动");
    expect(wrapper.className).toContain("md-table-scroll");
    // CSS 断言：焦点环消费 T01 的 --focus-ring（jsdom 无法计算伪类样式）
    expect(mobileCss).toMatch(
      /\.md-table-scroll:focus-visible\s*\{[^}]*outline:\s*2px solid var\(--focus-ring\)/
    );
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

    fireEvent.click(within(card).getByRole("button", { name: /^复制计划/ }));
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
    fireEvent.click(within(container).getByRole("button", { name: /^复制计划/ }));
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

  it("正文长 URL/行内代码在排版层强制换行（不受 pre/table 局部滚动影响）", () => {
    const longUrl = "https://example.com/" + "a".repeat(240);
    const { result } = renderers();
    const { container } = render(
      <div style={{ width: 320 }}>
        {result.current.renderMarkdown(`长链接 ${longUrl} 与行内 \`${longUrl}\`。`)}
      </div>
    );

    // jsdom 不应用外部 CSS/布局；断言排版层规则覆盖正常文本与行内代码。
    expect(container.querySelector("p")?.textContent).toContain(longUrl);
    expect(mobileCss).toMatch(
      /\.md-body p,[\s\S]*?\.md-body code:not\(pre code\)\s*\{[^}]*overflow-wrap:\s*anywhere[^}]*word-break:\s*break-word/
    );
    // 不把换行规则铺到 pre/table 上：它们继续各自局部滚动。
    expect(mobileCss).not.toMatch(/\.md-body pre\s*\{[^}]*overflow-wrap:\s*anywhere/);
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
      "mobile.msgRender.tableRegionAt",
    ];
    for (const key of keys) {
      expect(i18n.t(key, { lng: "zh" })).not.toBe(key);
      expect(i18n.t(key, { lng: "en" })).not.toBe(key);
    }
  });
});
