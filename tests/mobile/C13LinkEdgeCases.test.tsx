import { fireEvent, render, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { findLastFileReference } from "@/mobile/artifact-links";
import { useMessageRenderers } from "@/mobile/message-render";
import type { SessionFileEntry } from "@/mobile/api";
import type { ProjectedMessage } from "@/mobile/codexIpcApi";

function entry(path: string): SessionFileEntry {
  return {
    path,
    fileKey: `key:${path}`,
    lastSeq: 1,
    lastTs: null,
    hits: 1,
    modified: false,
    origin: "user",
  };
}

function message(id: string, text: string): ProjectedMessage {
  return { id, role: "user", kind: "userMessage", text, ts: null };
}

function lastReference(text: string, path: string, paths: string[], projectPath?: string) {
  return findLastFileReference(
    [message("old", path), message("new", text)],
    { path, fileKey: `key:${path}` },
    paths.map(entry),
    projectPath
  );
}

const uncPath = "\\\\server\\share\\docs\\design.md";
const localCases = [
  {
    name: "带 title 的 UNC",
    text: '[设计](<\\\\server\\share\\docs\\design.md> "标题")',
    path: uncPath,
    projectPath: undefined,
  },
  {
    name: "引用定义中的 UNC",
    text: '[设计][doc]\n\n[doc]: <\\\\server\\share\\docs\\design.md> "标题"',
    path: uncPath,
    projectPath: undefined,
  },
  {
    name: "UNC 工作区中的相对链接",
    text: "[设计](docs/design.md#part)",
    path: uncPath,
    projectPath: "\\\\server\\share",
  },
];

describe("C13 UNC 路径补充边界", () => {
  const cases = [
    {
      name: "转义引号 title",
      text: '[设计](<\\\\server\\share\\docs\\design.md> "标题 \\"说明\\"")',
      path: uncPath,
      base: undefined,
    },
    {
      name: "文件名 HTML 实体",
      text: "[设计](<\\\\server\\share\\docs\\a&amp;b.md>)",
      path: "\\\\server\\share\\docs\\a&b.md",
      base: undefined,
    },
    {
      name: "编码前导反斜杠",
      text: "[设计](%5C%5Cserver%5Cshare%5Cdocs%5Cdesign.md)",
      path: uncPath,
      base: undefined,
    },
    {
      name: "相对路径越过共享根",
      text: "[设计](../../design.md)",
      path: "\\\\server\\share\\design.md",
      base: "\\\\server\\share\\project",
    },
  ];

  it.each(cases)("$name 在真实正文中打开正确文件", ({ text, path, base }) => {
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([path]), projectPath: base })
    );
    const { getByRole } = render(result.current.renderMarkdown(text));
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith(path);
  });

  it.each(cases)("$name 的最近引用使用相同目标", ({ text, path, base }) => {
    expect(lastReference(text, path, [path], base)?.messageId).toBe("new");
  });
});

describe("C13 路径边界", () => {
  it.each(localCases)("$name 实际点击打开原文件", ({ text, path, projectPath }) => {
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([path]), projectPath })
    );
    const { getByRole } = render(result.current.renderMarkdown(text));
    fireEvent.click(getByRole("button", { name: "设计" }));
    if (text.includes("#part")) expect(openFile).toHaveBeenCalledWith(path, "part");
    else expect(openFile).toHaveBeenCalledWith(path);
  });

  it.each(localCases)("$name 定位到最新链接", ({ text, path, projectPath }) => {
    expect(lastReference(text, path, [path], projectPath)?.messageId).toBe("new");
  });

  it("编码的协议相对 URL 保持外链且不打开文件", () => {
    const openFile = vi.fn();
    const text = "[站外](%2F%2Fevil.example/design.md)";
    const { result } = renderHook(() =>
      useMessageRenderers({
        openFile,
        files: new Set(["//evil.example/design.md"]),
        projectPath: "/repo",
      })
    );
    const { getByRole, queryByRole } = render(result.current.renderMarkdown(text));
    expect(getByRole("link", { name: "站外" })).toBeTruthy();
    expect(queryByRole("button", { name: "站外" })).toBeNull();
    expect(openFile).not.toHaveBeenCalled();
  });

  it("编码的协议相对 URL 不被定位为本地文件引用", () => {
    const path = "//evil.example/design.md";
    expect(
      lastReference("[站外](%2F%2Fevil.example/design.md)", path, [path], "/repo")?.messageId
    ).toBe("old");
  });

  it("POSIX 反斜杠文件名与目录路径同时存在时打开精确文件", () => {
    const path = "/repo/docs\\design.md";
    const other = "/repo/docs/design.md";
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([other, path]), projectPath: "/repo" })
    );
    const { getByRole } = render(result.current.renderMarkdown("[设计](docs%5Cdesign.md)"));
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith(path);
  });

  it("POSIX 反斜杠文件名定位到精确文件而不是目录路径", () => {
    const path = "/repo/docs\\design.md";
    const other = "/repo/docs/design.md";
    expect(lastReference("[设计](docs%5Cdesign.md)", path, [other, path], "/repo")?.messageId).toBe(
      "new"
    );
    expect(
      lastReference("[设计](docs%5Cdesign.md)", other, [other, path], "/repo")?.messageId
    ).toBe("old");
  });

  it("用户自写 #file: 锚点保持页内链接，不打开文件", () => {
    const path = "/repo/design.md";
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([path]), projectPath: "/repo" })
    );
    const { getByRole, queryByRole } = render(
      result.current.renderMarkdown("[锚点](#file:%2Frepo%2Fdesign.md)")
    );
    expect(getByRole("link", { name: "锚点" }).getAttribute("href")).toBe(
      "#file:%2Frepo%2Fdesign.md"
    );
    expect(queryByRole("button", { name: "锚点" })).toBeNull();
    expect(openFile).not.toHaveBeenCalled();
  });

  it("用户自写 #file: 锚点不计入文件最近引用", () => {
    const path = "/repo/design.md";
    expect(
      lastReference("[锚点](#file:%2Frepo%2Fdesign.md)", path, [path], "/repo")?.messageId
    ).toBe("old");
  });

  it("非法编码的 #file: 锚点不会导致正文渲染崩溃或打开文件", () => {
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set<string>(), projectPath: "/repo" })
    );
    const { getByRole } = render(result.current.renderMarkdown("[锚点](#file:%E0%A4%A)"));
    expect(getByRole("link", { name: "锚点" })).toBeTruthy();
    expect(openFile).not.toHaveBeenCalled();
  });
});
