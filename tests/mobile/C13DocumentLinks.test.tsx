import { fireEvent, render, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { findLastFileReference } from "@/mobile/artifact-links";
import { resolveDocHref, useMessageRenderers } from "@/mobile/message-render";
import type { SessionFileEntry } from "@/mobile/api";
import type { ProjectedMessage } from "@/mobile/codexIpcApi";

function entryFor(path: string): SessionFileEntry {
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

function referenceMessage(id: string, text: string): ProjectedMessage {
  return { id, role: "user", kind: "userMessage", text, ts: null };
}

describe("C13 正文文档链接", () => {
  it("已知文件正文链接保持蓝色和下划线", () => {
    const path = "/repo/design.md";
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile: vi.fn(), files: new Set([path]) })
    );
    const { getByRole } = render(result.current.renderMarkdown(path));
    const link = getByRole("button", { name: path });
    expect(link.className).toContain("text-blue-600");
    expect(link.className).toContain("underline");
  });
  it("相对标题链接按工作区打开，并定位到该最新引用", () => {
    const path = "/repo/docs/design.md";
    const openFile = vi.fn();
    const files = new Set([path]);
    const text = "[设计](docs/design.md#section)";
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files, projectPath: "/repo" })
    );
    const { getByRole } = render(result.current.renderMarkdown(text));
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith(path, "section");
    const hit = findLastFileReference(
      [referenceMessage("old", path), referenceMessage("new", text)],
      { path, fileKey: `key:${path}` },
      [entryFor(path)],
      "/repo"
    );
    expect(hit?.messageId).toBe("new");
  });

  it("没有工作区基准时不从已知文件猜测相对链接目标", () => {
    const path = "/repo/docs/design.md";
    const hit = findLastFileReference(
      [referenceMessage("only", "[设计](docs/design.md#section)")],
      { path, fileKey: `key:${path}` },
      [entryFor(path)]
    );
    expect(hit).toBeNull();
  });

  it("重复引用的首个外链定义决定渲染和定位，不把后续本地定义当作引用", () => {
    const path = "/repo/docs/design.md";
    const text = `[设计][doc]\n\n[doc]: https://example.com/design.md\n[doc]: ${path}`;
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile: vi.fn(), files: new Set([path]), projectPath: "/repo" })
    );
    const { getByRole, queryByRole } = render(result.current.renderMarkdown(text));
    expect(getByRole("link", { name: "设计" }).getAttribute("href")).toBe(
      "https://example.com/design.md"
    );
    expect(queryByRole("button", { name: "设计" })).toBeNull();
    const hit = findLastFileReference(
      [referenceMessage("old", path), referenceMessage("new", text)],
      { path, fileKey: `key:${path}` },
      [entryFor(path)]
    );
    expect(hit?.messageId).toBe("old");
  });

  it("反斜杠盘符链接的实际打开路径与最近引用定位一致", () => {
    const path = "C:\\repo\\docs\\design.md";
    const text = "[设计](<C:\\repo\\docs\\design.md>)";
    const openFile = vi.fn();
    const { result } = renderHook(() => useMessageRenderers({ openFile, files: new Set([path]) }));
    const { getByRole } = render(result.current.renderMarkdown(text));
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith(path);
    const hit = findLastFileReference(
      [referenceMessage("old", path), referenceMessage("new", text)],
      { path, fileKey: `key:${path}` },
      [entryFor(path)]
    );
    expect(hit?.messageId).toBe("new");
  });
  it("Windows 盘符链接点击后打开宿主文件而非浏览器导航", () => {
    const openFile = vi.fn();
    const path = "C:/repo/docs/design.md";
    const { result } = renderHook(() => useMessageRenderers({ openFile, files: new Set([path]) }));
    const { getByRole, container } = render(
      result.current.renderMarkdown("[设计](C:/repo/docs/design.md#part)")
    );
    expect(container.querySelector("a")).toBeNull();
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith(path, "part");
  });

  it("UNC 链接点击后保留服务器和共享目录并打开宿主文件", () => {
    const openFile = vi.fn();
    const path = "\\\\server\\share\\design.md";
    const { result } = renderHook(() => useMessageRenderers({ openFile, files: new Set([path]) }));
    const { getByRole, container } = render(
      result.current.renderMarkdown("[设计](<\\\\server\\share\\design.md>)")
    );
    expect(container.querySelector("a")).toBeNull();
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith(path);
  });

  it("只剥离实际锚点和查询，保留文件名中编码的井号与问号", () => {
    const path = "/repo/docs/a#b?c.md";
    expect(resolveDocHref("docs/a%23b%3Fc.md?raw=1#part", "/repo", new Set([path]))).toBe(path);
  });

  it("最近引用定位选择标题链接对应的最新消息而非更早的裸路径", () => {
    const path = "/repo/docs/design.md";
    const entry: SessionFileEntry = {
      path,
      fileKey: "design-key",
      lastSeq: 1,
      lastTs: null,
      hits: 1,
      modified: false,
      origin: "user",
    };
    const message = (id: string, text: string): ProjectedMessage => ({
      id,
      role: "user",
      kind: "userMessage",
      text,
      ts: null,
    });
    const hit = findLastFileReference(
      [message("old", path), message("new", `[设计](${path}#section)`)],
      { path, fileKey: "design-key" },
      [entry]
    );
    expect(hit?.messageId).toBe("new");
  });
});
