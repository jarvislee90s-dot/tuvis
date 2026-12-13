// C13（收口补丁）：点击与反查共用的单一文件地址表示。
//
// 反例来源：最终评审 Important 8——`message-render.tsx:451` 只把「已知文件表」里的
// 路径交给定位器，合法但未列入 `/session-files` 的文档链接可以打开、却反向搜不到；
// 且点击侧只传 path+fragment，反查侧只能退化为「最近一次同路径引用」，打开的是哪条
// 消息无法保留。
//
// 本文件先于产品改动落盘（RED 基线），断言三类事实：
// 1. `parseArtifactHref(formatArtifactHref(x))` 往返等价（含 fragment / messageId）；
// 2. fragment 只是同一文件内的定位锚点，不改变目标身份（路径内嵌 fragment 与独立
//    字段等价——sameArtifactTarget 必须做这层归一）；
// 3. 打开「未列出」文档后，用点击捕获的地址反查能回到**精确的 messageId**，而不是
//    退化成最近一条同路径引用。
import { fireEvent, render, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  findLastFileReference,
  formatArtifactHref,
  parseArtifactHref,
  sameArtifactTarget,
  type ArtifactAddress,
} from "@/mobile/artifact-links";
import { useMessageRenderers } from "@/mobile/message-render";
import type { SessionFileEntry } from "@/mobile/api";
import type { ProjectedMessage } from "@/mobile/codexIpcApi";

const ADDRESS: ArtifactAddress = {
  sessionId: "sess-1",
  agentType: "codex",
  hostId: "host-1",
  path: "/repo/docs/design.md",
  fragment: "sec-2",
  messageId: "msg-7",
};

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

describe("C13 单一文件地址表示", () => {
  it("format → parse 往返等价（含 fragment 与 messageId）", () => {
    expect(parseArtifactHref(formatArtifactHref(ADDRESS))).toEqual(ADDRESS);
  });

  it("不带 fragment / messageId 的地址往返后不凭空补字段", () => {
    const address: ArtifactAddress = {
      sessionId: "sess-1",
      agentType: "claude",
      path: "/repo/docs/plain.md",
    };
    expect(parseArtifactHref(formatArtifactHref(address))).toEqual(address);
  });

  it("文件名里的 # ? % 与片段中的特殊字符不被往返破坏", () => {
    const address: ArtifactAddress = {
      ...ADDRESS,
      path: "/repo/docs/a#b?c 100%.md",
      fragment: "第 2 节&more",
    };
    expect(parseArtifactHref(formatArtifactHref(address))).toEqual(address);
  });

  it("非法或非本协议的 href 解析为 null", () => {
    expect(parseArtifactHref("https://example.com/a.md")).toBeNull();
    expect(parseArtifactHref("tuvis-artifact://file/?session_id=s1")).toBeNull();
    expect(parseArtifactHref("")).toBeNull();
  });

  it("同一消息带与不带 fragment 判为同一目标", () => {
    const withFragment: ArtifactAddress = { ...ADDRESS };
    const withoutFragment: ArtifactAddress = { ...ADDRESS, fragment: undefined };
    expect(sameArtifactTarget(withFragment, withoutFragment)).toBe(true);
    expect(sameArtifactTarget(withoutFragment, withFragment)).toBe(true);
  });

  it("路径内嵌 fragment 与独立 fragment 字段判为同一目标（归一）", () => {
    const legacy: ArtifactAddress = {
      sessionId: ADDRESS.sessionId,
      agentType: ADDRESS.agentType,
      hostId: ADDRESS.hostId,
      path: `${ADDRESS.path}#${ADDRESS.fragment}`,
      messageId: ADDRESS.messageId,
    };
    expect(sameArtifactTarget(legacy, ADDRESS)).toBe(true);
  });

  it("不同消息 / 不同路径 / 两侧都有但不同的主机不是同一目标", () => {
    expect(sameArtifactTarget(ADDRESS, { ...ADDRESS, messageId: "msg-8" })).toBe(false);
    expect(sameArtifactTarget(ADDRESS, { ...ADDRESS, path: "/repo/docs/other.md" })).toBe(false);
    expect(sameArtifactTarget(ADDRESS, { ...ADDRESS, hostId: "host-2" })).toBe(false);
  });

  it("一侧缺主机/消息身份时按「已确认的一方为准」不误判为不同目标", () => {
    expect(sameArtifactTarget(ADDRESS, { ...ADDRESS, hostId: undefined })).toBe(true);
    expect(sameArtifactTarget(ADDRESS, { ...ADDRESS, messageId: undefined })).toBe(true);
  });
});

describe("C13 点击捕获地址与精确反查", () => {
  it("点击正文文档链接时上报含 messageId 的地址，原有 openFile 契约不变", () => {
    const openFile = vi.fn();
    const onArtifactReference = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({
        openFile,
        files: new Set<string>(),
        projectPath: "/repo",
        artifactIdentity: { sessionId: "sess-1", agentType: "codex", hostId: "host-1" },
        onArtifactReference,
      })
    );
    const { getByRole } = render(
      result.current.renderMarkdown("[设计](../unlisted.md#part)", "msg-7")
    );
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(openFile).toHaveBeenCalledWith("/unlisted.md", "part");
    // T13：地址扩为 T09 单一形状——正文引用节点身份随点击上报（同消息多处时
    // 供 jumpHitNode 按 data-file-fragment/data-node-index 精确选中）。
    expect(onArtifactReference).toHaveBeenCalledWith({
      sessionId: "sess-1",
      agentType: "codex",
      hostId: "host-1",
      path: "/unlisted.md",
      fragment: "part",
      messageId: "msg-7",
      nodeIdentity: { kind: "body", nodeIndex: 0 },
    });
  });

  it("打开未列出文档后反查拿到点击时捕获的 messageId（不退化成最近一次引用）", () => {
    // 同一条未列入 /session-files 的链接在两条消息里出现：m-42 是用户真正点开的那条，
    // m-99 更晚。没有 messageId 时定位器必然选 m-99（旧行为），本用例要求回到 m-42。
    const text = "[设计](../unlisted.md#part)";
    const messages = [message("m-42", text), message("m-99", `再提一次 ${text}`)];
    const identity = { sessionId: "sess-1", agentType: "codex", hostId: "host-1" };
    let captured: ArtifactAddress | undefined;
    const { result } = renderHook(() =>
      useMessageRenderers({
        openFile: vi.fn(),
        files: new Set<string>(),
        projectPath: "/repo",
        artifactIdentity: identity,
        onArtifactReference: (address) => {
          captured = address;
        },
      })
    );
    const { getByRole } = render(result.current.renderMarkdown(text, "m-42"));
    fireEvent.click(getByRole("button", { name: "设计" }));
    expect(captured?.messageId).toBe("m-42");

    const exact = findLastFileReference(
      messages,
      { fileKey: null, path: captured!.path, messageId: captured!.messageId ?? null },
      [],
      "/repo"
    );
    expect(exact?.messageId).toBe("m-42");
    // 旧路径（无 messageId）只能得到最近一次引用——正是被修复的漂移。
    const nearest = findLastFileReference(
      messages,
      { fileKey: null, path: "/unlisted.md" },
      [],
      "/repo"
    );
    expect(nearest?.messageId).toBe("m-99");
  });

  it("已列入文件的链接仍以文件表身份键精确反查", () => {
    const path = "/repo/docs/design.md";
    const hit = findLastFileReference(
      [message("m-1", `[设计](${path}#a)`), message("m-2", `[设计](${path}#b)`)],
      { fileKey: `key:${path}`, path, messageId: "m-1" },
      [entry(path)],
      "/repo"
    );
    expect(hit?.messageId).toBe("m-1");
    expect(hit?.path).toBe(path);
  });
});
