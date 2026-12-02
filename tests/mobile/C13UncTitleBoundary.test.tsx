import { fireEvent, render, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { findLastFileReference } from "@/mobile/artifact-links";
import { useMessageRenderers } from "@/mobile/message-render";
import type { SessionFileEntry } from "@/mobile/api";
import type { ProjectedMessage } from "@/mobile/codexIpcApi";

const unc = String.raw`\\server\share\decoy.md`;
const singlePath = String.raw`/repo/\server\share\actual.md`;
const singleText = String.raw`[文档](<\server\share\actual.md> "提示 [诱饵](<\\server\share\decoy.md>)")`;
const externalText = String.raw`[站外](https://example.com/doc "提示 [诱饵](<\\server\share\decoy.md>)")`;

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

function reference(text: string, target: string) {
  const msg = (id: string, content: string): ProjectedMessage => ({
    id,
    role: "user",
    kind: "userMessage",
    text: content,
    ts: null,
  });
  return findLastFileReference(
    [msg("new", text)],
    { path: target, fileKey: `key:${target}` },
    [entry(singlePath), entry(unc)],
    "/repo"
  );
}

describe("C13 嵌套图片链接目标", () => {
  it("图片目标是 UNC 时外层单反斜杠仍打开工作区内的文件", () => {
    const openFile = vi.fn();
    const promoted = String.raw`\\server\share\actual.md`;
    const text = String.raw`[![图](<\\server\share\image.png>)](<\server\share\actual.md>)`;
    const { result } = renderHook(() =>
      useMessageRenderers({
        openFile,
        files: new Set([singlePath, promoted]),
        projectPath: "/repo",
      })
    );
    const { getByRole } = render(result.current.renderMarkdown(text));
    fireEvent.click(getByRole("button", { name: "图" }));
    expect(openFile).toHaveBeenCalledExactlyOnceWith(singlePath);
  });

  it("图片目标是普通 URL 时外层真实 UNC 仍打开 UNC 文件", () => {
    const openFile = vi.fn();
    const text = String.raw`[![图](https://example.com/image.png)](<\\server\share\decoy.md>)`;
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([unc]), projectPath: "/repo" })
    );
    const { getByRole } = render(result.current.renderMarkdown(text));
    fireEvent.click(getByRole("button", { name: "图" }));
    expect(openFile).toHaveBeenCalledExactlyOnceWith(unc);
  });
});

describe("C13 UNC title 边界", () => {
  it("单反斜杠目标不因 title 中的 UNC 形态改变实际打开路径", () => {
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([singlePath, unc]), projectPath: "/repo" })
    );
    const { getByRole } = render(result.current.renderMarkdown(singleText));
    fireEvent.click(getByRole("button", { name: "文档" }));
    expect(openFile).toHaveBeenCalledExactlyOnceWith(singlePath);
  });

  it("单反斜杠目标的引用不指向 title 中的 UNC 诱饵", () => {
    expect(reference(singleText, singlePath)?.messageId).toBe("new");
    expect(reference(singleText, unc)).toBeNull();
  });

  it("HTTPS 链接的 title 含 UNC 形态时仍显示外链", () => {
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set([singlePath, unc]), projectPath: "/repo" })
    );
    const { getByRole, queryByRole } = render(result.current.renderMarkdown(externalText));
    expect(getByRole("link", { name: "站外" }).getAttribute("href")).toBe(
      "https://example.com/doc"
    );
    expect(queryByRole("button", { name: "站外" })).toBeNull();
    expect(openFile).not.toHaveBeenCalled();
  });

  it("HTTPS 链接的 title 不产生 UNC 文件引用", () => {
    expect(reference(externalText, unc)).toBeNull();
  });
});
