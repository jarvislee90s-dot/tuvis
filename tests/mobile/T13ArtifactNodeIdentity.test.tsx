// T13 × T09：正文点击地址的节点身份接线。
//
// 契约（单一地址形状 `artifact-links.ArtifactAddress`）：
// - 交互式 file-link / doc-link 暴露 `data-file-fragment`（原始片段，无则不加）
//   与 `data-node-index`（正文引用节点序号；与 markdownDocumentLinks 文档顺序一致），
//   供 SessionDetail 的 jumpHitNode 在同消息同路径多处引用中选中点中的那一处；
// - `onArtifactReference` 收到的地址带 `nodeIdentity: {kind:"body", nodeIndex}`，
//   不另造地址类型、不把 fragment 拼进 path；可被 T09 的编解码与
//   `artifactJumpTargetOf` 原样消费。
import { cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  artifactJumpTargetOf,
  formatArtifactHref,
  parseArtifactHref,
  type ArtifactAddress,
} from "@/mobile/artifact-links";
import { markdownDocumentLinks, useMessageRenderers } from "@/mobile/message-render";

afterEach(cleanup);

const FILES = new Set(["/ws/a.md", "/ws/b.md"]);
const TEXT = [
  "第一处 [甲](/ws/a.md#L1-L3)，第二处 [乙](/ws/a.md#L9)。",
  "",
  "裸路径 /ws/b.md。",
].join("\n");

function renderAddresses() {
  const addresses: ArtifactAddress[] = [];
  const openFile = vi.fn();
  const { result } = renderHook(() =>
    useMessageRenderers({
      openFile,
      files: FILES,
      projectPath: "/ws",
      artifactIdentity: { sessionId: "s1", agentType: "codex", hostId: "h1" },
      onArtifactReference: (address) => addresses.push(address),
    })
  );
  render(result.current.renderMarkdown(TEXT, "msg-9"));
  return { addresses, openFile };
}

describe("T13 × T09：正文链接节点身份", () => {
  it("过程文本和计划链接上报原消息地址", () => {
    const onArtifactReference = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({
        openFile: vi.fn(),
        files: FILES,
        projectPath: "/ws",
        artifactIdentity: { sessionId: "s1", agentType: "codex", hostId: "h1" },
        onArtifactReference,
      })
    );
    const base = { seq: 1, role: "assistant", ts: 1, collapsed: false };
    const view = render(
      result.current.renderBody({ ...base, kind: "thinking", content: "读取 /ws/a.md" }, "m1")
    );
    fireEvent.click(screen.getByTestId("file-link"));
    expect(onArtifactReference).toHaveBeenLastCalledWith(
      expect.objectContaining({
        path: "/ws/a.md",
        messageId: "m1",
        nodeIdentity: { kind: "body", nodeIndex: 0 },
      })
    );
    view.rerender(
      result.current.renderBody({ ...base, kind: "plan", content: "[计划](/ws/a.md#L3)" }, "m2")
    );
    fireEvent.click(screen.getByTestId("doc-link"));
    expect(onArtifactReference).toHaveBeenLastCalledWith(
      expect.objectContaining({ path: "/ws/a.md", fragment: "L3", messageId: "m2" })
    );
    view.rerender(
      result.current.renderBody({ ...base, kind: "plan-file", content: "/ws/a.md" }, "m3")
    );
    fireEvent.click(screen.getByTestId("plan-file-open-1"));
    expect(onArtifactReference).toHaveBeenLastCalledWith(
      expect.objectContaining({ path: "/ws/a.md", messageId: "m3", nodeIdentity: { kind: "body" } })
    );
  });
  it("同消息同文件不同片段：DOM 暴露片段与节点序号，地址带 nodeIdentity", () => {
    const { addresses, openFile } = renderAddresses();
    const links = screen.getAllByTestId(/^(doc-link|file-link)$/);
    // 文档顺序与 markdownDocumentLinks 的收集顺序一致（甲、乙、裸路径）。
    expect(links.map((link) => link.getAttribute("data-file-path"))).toEqual([
      "/ws/a.md",
      "/ws/a.md",
      "/ws/b.md",
    ]);
    expect(markdownDocumentLinks(TEXT, FILES, "/ws")).toEqual([
      { path: "/ws/a.md", fragment: "L1-L3" },
      { path: "/ws/a.md", fragment: "L9" },
      { path: "/ws/b.md", fragment: null },
    ]);
    // 可点区属性：片段原始值 + 稳定节点序号；无片段的裸路径不加片段属性。
    expect(links.map((link) => link.getAttribute("data-file-fragment"))).toEqual([
      "L1-L3",
      "L9",
      null,
    ]);
    expect(links.map((link) => link.getAttribute("data-node-index"))).toEqual(["0", "1", "2"]);
    expect(links[2].hasAttribute("data-file-fragment")).toBe(false);

    // 点击第二处（同路径不同片段）：地址必须选中该处，而不是最后同路径节点。
    fireEvent.click(links[1]);
    expect(openFile).toHaveBeenCalledWith("/ws/a.md", "L9");
    expect(addresses).toHaveLength(1);
    expect(addresses[0]).toEqual({
      sessionId: "s1",
      agentType: "codex",
      hostId: "h1",
      path: "/ws/a.md",
      fragment: "L9",
      messageId: "msg-9",
      nodeIdentity: { kind: "body", nodeIndex: 1 },
    });
  });

  it("地址是 T09 单一形状：artifactJumpTargetOf 原样映射，编解码往返保留节点身份", () => {
    const { addresses } = renderAddresses();
    fireEvent.click(screen.getAllByTestId(/^(doc-link|file-link)$/)[0]);
    const target = artifactJumpTargetOf(addresses[0], null);
    expect(target).toEqual({
      fileKey: null,
      path: "/ws/a.md",
      messageId: "msg-9",
      fragment: "L1-L3",
      nodeIdentity: { kind: "body", nodeIndex: 0 },
    });
    const parsed = parseArtifactHref(formatArtifactHref(addresses[0]));
    expect(parsed).toEqual(addresses[0]);
  });

  it("jumpHitNode 可按片段或节点序号唯一选中同一消息内的不同引用节点", () => {
    renderAddresses();
    const samePath = [...document.querySelectorAll<HTMLElement>('[data-file-path="/ws/a.md"]')];
    expect(samePath).toHaveLength(2);
    expect(
      samePath.filter((node) => node.getAttribute("data-file-fragment") === "L1-L3")
    ).toHaveLength(1);
    expect(samePath.filter((node) => node.getAttribute("data-node-index") === "1")).toHaveLength(1);
  });
});
