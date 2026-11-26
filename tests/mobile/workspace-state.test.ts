// T05：工作区选择 / 草稿 / 阅读状态与展示宿主分离。
//
// 本文件先于实现落盘（红灯）：旧结构把草稿、预览、滚动位置都放进唯一挂载的
// SessionDetail —— 离开会话即丢、A/B 共用一个宿主就可能串态。这里用纯 store +
// useSyncExternalStore 的 React harness 模拟「卸载再挂回」，断言状态在组件生命周期
// 之外仍按「主机|工具:会话」隔离保存。
import { createElement, useCallback, useSyncExternalStore } from "react";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  EMPTY_WORKSPACE_STATE,
  createWorkspaceState,
  createWorkspaceStore,
  validatePreview,
  workspaceKey,
  type SerializablePreview,
  type WorkspaceState,
  type WorkspaceStore,
} from "@/mobile/workspace-state";

const SESSION_A = { agentType: "claude", id: "sess-a" } as const;
const SESSION_B = { agentType: "claude", id: "sess-b" } as const;
const SESSION_A_OTHER_TOOL = { agentType: "codex", id: "sess-a" } as const;

function preview(
  open: SerializablePreview["open"],
  over: Partial<SerializablePreview> = {}
): SerializablePreview {
  return {
    sheet: open.kind === "subagent" ? "subagents" : "files",
    open,
    mode: "split-h",
    backToList: true,
    openSeq: 1,
    ...over,
  };
}

function filePreview(path: string, over: Partial<SerializablePreview> = {}): SerializablePreview {
  return preview({ kind: "file", path }, over);
}

afterEach(() => {
  cleanup();
});

describe("workspaceKey：主机 + 工具 + 会话身份", () => {
  it("键 = scope|agentType:id，不同主机 / 工具 / 会话互不相等", () => {
    expect(workspaceKey("https://host-a", SESSION_A)).toBe("https://host-a|claude:sess-a");
    expect(workspaceKey("https://host-b", SESSION_A)).not.toBe(
      workspaceKey("https://host-a", SESSION_A)
    );
    expect(workspaceKey("https://host-a", SESSION_A_OTHER_TOOL)).not.toBe(
      workspaceKey("https://host-a", SESSION_A)
    );
    expect(workspaceKey("https://host-a", SESSION_B)).not.toBe(
      workspaceKey("https://host-a", SESSION_A)
    );
  });
});

describe("store：A/B 会话状态隔离", () => {
  it("A 的草稿/滚动/预览/文件范围/比例不进 B；切回 A 原样恢复", () => {
    const store = createWorkspaceStore();
    const keyA = workspaceKey("https://host", SESSION_A);
    const keyB = workspaceKey("https://host", SESSION_B);

    // 新键的初值：空草稿、贴底、无预览、默认文件范围与比例
    expect(store.get(keyA)).toEqual(createWorkspaceState());
    expect(store.get(keyA).followBottom).toBe(true);
    expect(store.get(keyA).fileScope).toBe(200);
    expect(store.get(keyA).fileRatioV).toBe(0.5);
    expect(store.get(keyA).fileRatioH).toBe(0.5);

    store.update(keyA, {
      draft: "A 的草稿",
      scrollTop: 1234,
      followBottom: false,
      preview: filePreview("/tmp/a.txt"),
      previewInitialized: true,
      fileScope: 500,
      fileRatioV: 0.35,
      fileRatioH: 0.65,
    });

    // B 是新会话：绝不能看到 A 的草稿或文件
    const b = store.get(keyB);
    expect(b.draft).toBe("");
    expect(b.preview).toBeNull();
    expect(b.scrollTop).toBe(0);
    expect(b.followBottom).toBe(true);
    expect(b.fileScope).toBe(200);

    store.update(keyB, {
      draft: "B 的草稿",
      scrollTop: 88,
      followBottom: false,
      preview: filePreview("/tmp/b.txt"),
      previewInitialized: true,
      fileScope: 1000,
    });

    // B 的写入不改 A
    expect(store.get(keyA).draft).toBe("A 的草稿");
    expect(store.get(keyA).scrollTop).toBe(1234);
    expect(store.get(keyA).preview?.open).toEqual({ kind: "file", path: "/tmp/a.txt" });
    expect(store.get(keyA).fileScope).toBe(500);
    expect(store.get(keyA).fileRatioV).toBe(0.35);
    expect(store.get(keyA).fileRatioH).toBe(0.65);

    // 切回 A：仍是 A 自己的整套状态（模拟离开详情页再返回）
    const restored = store.get(keyA);
    expect(restored.draft).toBe("A 的草稿");
    expect(restored.scrollTop).toBe(1234);
    expect(restored.followBottom).toBe(false);
    expect(restored.preview?.open).toEqual({ kind: "file", path: "/tmp/a.txt" });
    expect(restored.fileScope).toBe(500);

    // 工具不同但会话 id 相同的另一条会话也不共享
    expect(store.get(workspaceKey("https://host", SESSION_A_OTHER_TOOL)).draft).toBe("");
  });

  it("空预览是合法状态：previewInitialized 区分「用户主动关闭」与「从未初始化」", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    expect(store.get(key).previewInitialized).toBe(false);
    store.update(key, { preview: null, previewInitialized: true });
    expect(store.get(key).preview).toBeNull();
    expect(store.get(key).previewInitialized).toBe(true);
  });
});

describe("store：不可变更新与按 key 订阅", () => {
  it("update 生成新快照，旧快照保持不变（深比较数据也不被改写）", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    const originalPreview = filePreview("/tmp/a.txt");
    store.update(key, { preview: originalPreview, previewInitialized: true });

    const first = store.get(key);
    store.update(key, { draft: "新稿", preview: filePreview("/tmp/b.txt") });
    const second = store.get(key);

    expect(second).not.toBe(first);
    expect(first.draft).toBe("");
    expect(first.preview?.open).toEqual({ kind: "file", path: "/tmp/a.txt" });
    expect(second.draft).toBe("新稿");
    expect(second.preview?.open).toEqual({ kind: "file", path: "/tmp/b.txt" });
    // 原预览对象未被就地改写
    expect(originalPreview.open).toEqual({ kind: "file", path: "/tmp/a.txt" });
    // 快照在无变化时保持引用稳定（useSyncExternalStore 的前提）
    expect(store.get(key)).toBe(second);
  });

  it("更新 A 只通知 A 的订阅者；重复同值不通知；退订后不再通知", () => {
    const store = createWorkspaceStore();
    const keyA = workspaceKey("https://host", SESSION_A);
    const keyB = workspaceKey("https://host", SESSION_B);
    const listenerA = vi.fn();
    const listenerB = vi.fn();
    const unsubscribeA = store.subscribe(keyA, listenerA);
    store.subscribe(keyB, listenerB);

    store.update(keyB, { draft: "B" });
    expect(listenerA).not.toHaveBeenCalled();
    expect(listenerB).toHaveBeenCalledTimes(1);

    store.update(keyA, { draft: "A" });
    expect(listenerA).toHaveBeenCalledTimes(1);
    expect(listenerB).toHaveBeenCalledTimes(1);

    // 同值更新：无变化、无通知、快照引用不变
    const snapshot = store.get(keyA);
    store.update(keyA, { draft: "A" });
    expect(listenerA).toHaveBeenCalledTimes(1);
    expect(store.get(keyA)).toBe(snapshot);

    unsubscribeA();
    store.update(keyA, { draft: "A2" });
    expect(listenerA).toHaveBeenCalledTimes(1);
  });

  it("drop 清掉该 key 并通知订阅者，再读回到新会话默认值", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    const listener = vi.fn();
    store.update(key, { draft: "待清" });
    store.subscribe(key, listener);

    store.drop(key);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.get(key)).toEqual(createWorkspaceState());
    expect(store.get(key).draft).toBe("");
  });
});

// ============================================================
// F04：草稿版本 + 条件清稿（发送回执不得清掉后来输入的新草稿）
// ============================================================

describe("store：草稿版本与条件清稿", () => {
  it("默认 draftVersion=0；setDraft 实际变化才前移版本并通知，同值不通知", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    const listener = vi.fn();
    store.subscribe(key, listener);

    expect(store.get(key).draftVersion).toBe(0);

    store.setDraft(key, "第一版");
    const first = store.get(key);
    expect(first.draft).toBe("第一版");
    expect(first.draftVersion).toBe(1);
    expect(listener).toHaveBeenCalledTimes(1);

    // 同值：不换引用、不通知、版本不前移（否则提交版本会被无意义地作废）
    store.setDraft(key, "第一版");
    expect(store.get(key)).toBe(first);
    expect(store.get(key).draftVersion).toBe(1);
    expect(listener).toHaveBeenCalledTimes(1);

    store.setDraft(key, "第二版");
    expect(store.get(key).draft).toBe("第二版");
    expect(store.get(key).draftVersion).toBe(2);
    expect(listener).toHaveBeenCalledTimes(2);
  });

  it("setDraft 支持函数式更新：基于 store 当前值（跨挂载/同拍连续更新不丢）", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);

    store.setDraft(key, "前缀");
    store.setDraft(key, (prev) => `${prev} + 后缀`);
    expect(store.get(key).draft).toBe("前缀 + 后缀");
    expect(store.get(key).draftVersion).toBe(2);

    // 函数式同值同样不通知/不前移
    const snapshot = store.get(key);
    store.setDraft(key, (prev) => prev);
    expect(store.get(key)).toBe(snapshot);
    expect(store.get(key).draftVersion).toBe(2);
  });

  it("clearDraftIfVersion：旧版本无效（草稿保留、版本不动、不通知）；当前版本清空并再前移", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    store.setDraft(key, "已提交的旧稿");
    const submittedVersion = store.get(key).draftVersion;
    const listener = vi.fn();
    store.subscribe(key, listener);

    // 发送后用户又输入了新草稿 → 版本已前移
    store.setDraft(key, "回执返回前的新草稿");
    const withNewDraft = store.get(key);
    listener.mockClear();

    // 旧回执携带的是提交版本：不得清掉新草稿
    expect(store.clearDraftIfVersion(key, submittedVersion)).toBe(false);
    expect(store.get(key)).toBe(withNewDraft);
    expect(store.get(key).draft).toBe("回执返回前的新草稿");
    expect(store.get(key).draftVersion).toBe(withNewDraft.draftVersion);
    expect(listener).not.toHaveBeenCalled();

    // 当前版本回执：清空并再前移（防同一版本回执二次清除）
    const currentVersion = store.get(key).draftVersion;
    expect(store.clearDraftIfVersion(key, currentVersion)).toBe(true);
    expect(store.get(key).draft).toBe("");
    expect(store.get(key).draftVersion).toBe(currentVersion + 1);
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it("版本按会话/主机隔离：A 的回执版本不作用于 B 的草稿", () => {
    const store = createWorkspaceStore();
    const keyA = workspaceKey("https://host", SESSION_A);
    const keyB = workspaceKey("https://host", SESSION_B);
    const keyAOtherHost = workspaceKey("https://other-host", SESSION_A);

    store.setDraft(keyA, "A 的草稿");
    store.setDraft(keyB, "B 的草稿");
    store.setDraft(keyAOtherHost, "另一主机的 A");
    store.setDraft(keyAOtherHost, "另一主机的 A 新稿");
    const submittedA = store.get(keyA).draftVersion;

    // B 先编辑（版本同为 1）——A 的旧版本号不得误清 B
    store.setDraft(keyB, "B 的新草稿");
    expect(store.get(keyB).draftVersion).toBe(2);
    expect(store.clearDraftIfVersion(keyB, submittedA)).toBe(false);
    expect(store.get(keyB).draft).toBe("B 的新草稿");

    // 另一主机同 id 的会话同样独立（版本已前移，A 的提交版本不命中）
    expect(store.clearDraftIfVersion(keyAOtherHost, submittedA)).toBe(false);
    expect(store.get(keyAOtherHost).draft).toBe("另一主机的 A 新稿");

    // A 本身仍按自己的版本正常清除
    expect(store.clearDraftIfVersion(keyA, submittedA)).toBe(true);
    expect(store.get(keyA).draft).toBe("");
    expect(store.get(keyB).draft).toBe("B 的新草稿");
  });
});

describe("validatePreview：预览目标失效退回文件列表", () => {
  it("无预览 / 看板态原样保留", () => {
    const noPreview = validatePreview(null, [], []);
    expect(noPreview).toEqual({ preview: null, stale: false, reason: null });

    const board = preview({ kind: "none" });
    const result = validatePreview(board, [], []);
    expect(result.preview).toBe(board);
    expect(result.stale).toBe(false);
    expect(result.reason).toBeNull();
  });

  it("文件仍存在 → 保留目标，不判失效", () => {
    const stored = filePreview("/tmp/a.txt");
    const result = validatePreview(stored, ["/tmp/a.txt", "/tmp/b.txt"], ["sa-1"]);
    expect(result.preview).toBe(stored);
    expect(result.stale).toBe(false);
    expect(result.reason).toBeNull();
  });

  it("文件不存在 → 回到文件列表 + stale 原因（不保留无效目标）", () => {
    const stored = filePreview("/tmp/gone.txt", { mode: "fullscreen" });
    const result = validatePreview(stored, ["/tmp/a.txt"], []);
    expect(result.stale).toBe(true);
    expect(result.reason).toBe("file-missing");
    expect(result.preview).toEqual({
      ...stored,
      sheet: "files",
      open: { kind: "none" },
      backToList: true,
    });
  });

  it("子 agent 仍存在 → 保留目标；已消失 → 回到文件列表 + stale 原因", () => {
    const present = preview({ kind: "subagent", id: "sa-1" });
    const kept = validatePreview(present, [], ["sa-1"]);
    expect(kept.preview).toBe(present);
    expect(kept.stale).toBe(false);

    const missing = preview({ kind: "subagent", id: "sa-gone" });
    const result = validatePreview(missing, ["/tmp/a.txt"], ["sa-1"]);
    expect(result.stale).toBe(true);
    expect(result.reason).toBe("subagent-missing");
    expect(result.preview).toEqual({
      ...missing,
      sheet: "files",
      open: { kind: "none" },
      backToList: true,
    });
  });
});

// ============================================================
// React harness：模拟「会话详情卸载再挂回」与两个 key 并存
// ============================================================

function WorkspaceProbe({ store, workspaceId }: { store: WorkspaceStore; workspaceId: string }) {
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(workspaceId, onChange),
    [store, workspaceId]
  );
  const getSnapshot = useCallback(() => store.get(workspaceId), [store, workspaceId]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  return createElement(
    "div",
    { "data-testid": `probe-${workspaceId}` },
    createElement("span", { "data-testid": `draft-${workspaceId}` }, state.draft),
    createElement("span", { "data-testid": `scroll-${workspaceId}` }, String(state.scrollTop)),
    createElement(
      "span",
      { "data-testid": `preview-${workspaceId}` },
      state.preview?.open.kind === "file" ? state.preview.open.path : "none"
    )
  );
}

describe("挂载/卸载模拟：状态不再由单个 SessionDetail 生命周期持有", () => {
  it("卸载 A 后写入的阅读位置，重新挂载 A 仍读得到；并存的 B 永远不串 A", () => {
    const store = createWorkspaceStore();
    const keyA = workspaceKey("https://host", SESSION_A);
    const keyB = workspaceKey("https://host", SESSION_B);

    store.update(keyA, {
      draft: "A 未发送",
      scrollTop: 640,
      followBottom: false,
      preview: filePreview("/tmp/a.txt"),
      previewInitialized: true,
    });

    // 挂载 A → 显示 A 的状态
    const firstMount = render(createElement(WorkspaceProbe, { store, workspaceId: keyA }));
    expect(screen.getByTestId(`draft-${keyA}`).textContent).toBe("A 未发送");
    expect(screen.getByTestId(`scroll-${keyA}`).textContent).toBe("640");
    expect(screen.getByTestId(`preview-${keyA}`).textContent).toBe("/tmp/a.txt");

    // 卸载 A（等价返回看板）；卸载期间仍可记录最后阅读位置
    firstMount.unmount();
    act(() => {
      store.update(keyA, { scrollTop: 900 });
    });

    // 重新挂载 A：状态恢复（若状态仍由组件 useState 持有，此处必红）
    render(createElement(WorkspaceProbe, { store, workspaceId: keyA }));
    expect(screen.getByTestId(`draft-${keyA}`).textContent).toBe("A 未发送");
    expect(screen.getByTestId(`scroll-${keyA}`).textContent).toBe("900");
    expect(screen.getByTestId(`preview-${keyA}`).textContent).toBe("/tmp/a.txt");

    // 并存 B：独立空状态；更新 B 不改变 A 的 DOM
    render(createElement(WorkspaceProbe, { store, workspaceId: keyB }));
    expect(screen.getByTestId(`draft-${keyB}`).textContent).toBe("");
    expect(screen.getByTestId(`scroll-${keyB}`).textContent).toBe("0");
    expect(screen.getByTestId(`preview-${keyB}`).textContent).toBe("none");

    act(() => {
      store.update(keyB, {
        draft: "B 未发送",
        scrollTop: 12,
        preview: filePreview("/tmp/b.txt"),
      });
    });
    expect(screen.getByTestId(`draft-${keyB}`).textContent).toBe("B 未发送");
    expect(screen.getByTestId(`draft-${keyA}`).textContent).toBe("A 未发送");
    expect(screen.getByTestId(`scroll-${keyA}`).textContent).toBe("900");
    expect(screen.getByTestId(`preview-${keyA}`).textContent).toBe("/tmp/a.txt");
  });

  it("默认空状态常量是冻结单例（无 key 路由不新建状态）", () => {
    expect(Object.isFrozen(EMPTY_WORKSPACE_STATE)).toBe(true);
    const store = createWorkspaceStore();
    expect(store.get("some-key")).not.toBe(EMPTY_WORKSPACE_STATE);
    expect(store.get("some-key")).toEqual(EMPTY_WORKSPACE_STATE as WorkspaceState);
  });
});
