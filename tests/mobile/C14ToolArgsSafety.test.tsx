import {
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import * as messageRender from "@/mobile/message-render";
import type { ArchivedSession } from "@/mobile/api";
import { pinZhNavigator } from "./pinZhNavigator";

const card: ArchivedSession = {
  sessionId: "c14-archive",
  agentType: "codex",
  projectPath: "/tmp/p1",
  projectName: "p1",
  title: "归档",
  lastStatus: "idle",
  lastSeenAt: "2026-01-01T00:00:00Z",
};

function archiveWithArgs(toolArgs?: string) {
  vi.stubGlobal(
    "fetch",
    vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            hostId: "c14-host",
            messages: [
              {
                seq: 1,
                role: "assistant",
                content: "工具调用",
                kind: "tool-call",
                toolName: "Bash",
                toolArgs,
                collapsed: true,
                ts: 1,
              },
            ],
            truncated: false,
          }),
          { headers: { "content-type": "application/json" } }
        )
    )
  );
  render(<ArchiveDetail session={card} hostId="c14-host" onBack={() => {}} />);
}

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("C14 工具参数语义和资源边界", () => {
  it("格式化保留超出安全整数范围的数字原始字面量", () => {
    const original = '{"n":9007199254740993,"exponent":1e+30}';
    expect(messageRender.formatToolArgs(original)).toEqual({
      format: "json",
      original,
      display: '{\n  "n": 9007199254740993,\n  "exponent": 1e+30\n}',
    });
  });

  it("格式化保留重复键、键顺序和字符串转义", () => {
    const original = '{"2":"\\u0061","1":1,"2":"second"}';
    expect(messageRender.formatToolArgs(original)).toEqual({
      format: "json",
      original,
      display: '{\n  "2": "\\u0061",\n  "1": 1,\n  "2": "second"\n}',
    });
  });

  it("深度嵌套回落原串", () => {
    const original = `${"[".repeat(5000)}0${"]".repeat(5000)}`;
    expect(messageRender.formatToolArgs(original)).toEqual({
      format: "text",
      original,
      display: original,
    });
  });

  it("浅层宽数组的格式化输出超过上限时回落原串", () => {
    const original = `[${Array(5000).fill(0).join(",")}]`;
    expect(original.length).toBeLessThan(messageRender.TOOL_ARGS_PRETTY_MAX_CHARS);
    expect(JSON.stringify(JSON.parse(original), null, 2).length).toBeGreaterThan(
      messageRender.TOOL_ARGS_PRETTY_MAX_CHARS
    );
    const view = messageRender.formatToolArgs(original);
    expect(view.format).toBe("text");
    expect(view.original).toBe(original);
    expect(view.display).toBe(original);
  });

  it("格式化输出超过尺寸上限时回落原串", () => {
    const original = `${"[".repeat(300)}0${"]".repeat(300)}`;
    expect(original.length).toBeLessThan(messageRender.TOOL_ARGS_PRETTY_MAX_CHARS);
    expect(JSON.stringify(JSON.parse(original), null, 2).length).toBeGreaterThan(
      messageRender.TOOL_ARGS_PRETTY_MAX_CHARS
    );
    expect(messageRender.formatToolArgs(original)).toEqual({
      format: "text",
      original,
      display: original,
    });
  });
});

describe("C14 实时工具参数", () => {
  it("实时工具参数复制逐字保留源字符串而非格式化结果", async () => {
    const original = ' \n{ "command" : "ls",\n\t"path": "/tmp" }  \n';
    const writeText = vi.fn().mockResolvedValue(undefined);
    const descriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      const { result } = renderHook(() =>
        messageRender.useMessageRenderers({ openFile: vi.fn(), files: new Set() })
      );
      render(
        result.current.renderBody({
          seq: 1,
          role: "assistant",
          kind: "tool-call",
          content: "工具调用",
          toolName: "Bash",
          toolArgs: original,
          ts: 1,
        })
      );
      const args = screen.getByTestId("tool-args-1");
      expect(args.querySelector("pre")?.textContent).not.toBe(original);
      fireEvent.click(within(args).getByTestId("copy-button"));
      await waitFor(() => expect(writeText).toHaveBeenCalledExactlyOnceWith(original));
    } finally {
      if (descriptor) Object.defineProperty(navigator, "clipboard", descriptor);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("剪贴板 API 不存在时提示失败并允许选择逐字原文", async () => {
    const original = ' { "command" : "ls" } \n';
    const descriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
    try {
      const { result } = renderHook(() =>
        messageRender.useMessageRenderers({ openFile: vi.fn(), files: new Set() })
      );
      render(
        result.current.renderBody({
          seq: 1,
          role: "assistant",
          kind: "tool-call",
          content: "工具调用",
          toolName: "Bash",
          toolArgs: original,
          ts: 1,
        })
      );
      const args = screen.getByTestId("tool-args-1");
      fireEvent.click(within(args).getByTestId("copy-button"));
      expect(await within(args).findByRole("alert")).toBeTruthy();
      expect(within(args).queryByRole("status")).toBeNull();
      const raw = within(args).getByText(
        (_, element) => element?.textContent === original && element.children.length === 0
      );
      const selection = window.getSelection()!;
      const range = document.createRange();
      range.selectNodeContents(raw);
      selection.removeAllRanges();
      selection.addRange(range);
      expect(selection.toString()).toBe(original);
      selection.removeAllRanges();
    } finally {
      if (descriptor) Object.defineProperty(navigator, "clipboard", descriptor);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });
});

describe("C14 归档工具参数", () => {
  it("折叠时不格式化参数，展开后才格式化", async () => {
    const format = vi.spyOn(messageRender, "formatToolArgs");
    archiveWithArgs('{"command":"ls"}');
    const toggle = await screen.findByTestId("msg-1-toggle");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(format).not.toHaveBeenCalled();
    fireEvent.click(toggle);
    expect(format).toHaveBeenCalledWith('{"command":"ls"}');
    expect(screen.getByTestId("archive-tool-args-1")).toBeTruthy();
  });

  it("剪贴板拒绝时提示失败并允许选择逐字原文", async () => {
    const original = ' { "command" : "ls" } \n';
    const writeText = vi.fn().mockRejectedValue(new Error("denied"));
    const descriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      archiveWithArgs(original);
      fireEvent.click(await screen.findByTestId("msg-1-toggle"));
      const args = screen.getByTestId("archive-tool-args-1");
      fireEvent.click(within(args).getByTestId("copy-button"));
      await waitFor(() => expect(within(args).getByRole("alert")).toBeTruthy());
      expect(writeText).toHaveBeenCalledWith(original);
      const raw = within(args).getByText(
        (_, element) => element?.textContent === original && element.children.length === 0
      );
      const range = document.createRange();
      range.selectNodeContents(raw);
      const selection = window.getSelection()!;
      selection.removeAllRanges();
      selection.addRange(range);
      expect(selection.toString()).toBe(original);
      selection.removeAllRanges();
    } finally {
      if (descriptor) Object.defineProperty(navigator, "clipboard", descriptor);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("没有参数时展开不显示复制按钮", async () => {
    archiveWithArgs();
    fireEvent.click(await screen.findByTestId("msg-1-toggle"));
    const message = screen.getByTestId("msg-1");
    expect(within(message).queryByTestId("archive-tool-args-1")).toBeNull();
    expect(within(message).queryByTestId("copy-button")).toBeNull();
  });
});
