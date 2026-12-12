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
  type WorkspacePendingSend,
  type WorkspaceSendOutcome,
  type WorkspaceState,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { PendingAttachment } from "@/mobile/attachments";
import { currentPairingEpoch, advancePairingEpoch } from "@/mobile/pairing-epoch";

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
  it("同工具同 SID 的 OpenCode 窗口与 DSH 实例独立保存草稿", () => {
    const store = createWorkspaceStore();
    const keys = [
      ...["w1", "w2"].map((windowIdentity) =>
        workspaceKey("host", { agentType: "opencode", id: "same", pid: 42, windowIdentity })
      ),
      ...["a", "b"].map((dshInstanceId) =>
        workspaceKey("host", { agentType: "dsh", id: "same", dshInstanceId })
      ),
    ];
    keys.forEach((key, i) => store.setDraft(key, String(i)));
    expect(keys.map((key) => store.get(key).draft)).toEqual(["0", "1", "2", "3"]);
  });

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

describe("附件上传租约", () => {
  it("直接替换附件时撤销被移除条目的租约", () => {
    const store = createWorkspaceStore();
    const key = "upload-replacement";
    store.setAttachments(key, [{ id: "old", name: "old", isImage: false, status: "uploading" }]);
    expect(store.beginAttachmentUpload(key, "old", "attempt")).toBe(true);
    store.setAttachments(key, [{ id: "new", name: "new", isImage: false, status: "ready" }]);
    expect(store.ownsAttachmentUpload(key, "old", "attempt")).toBe(false);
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

    store.setDraft(keyA, "A 的草稿");
    store.update(keyA, {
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

    store.setDraft(keyB, "B 的草稿");
    store.update(keyB, {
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
    store.setDraft(key, "新稿");
    store.update(key, { preview: filePreview("/tmp/b.txt") });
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

    store.setDraft(keyB, "B");
    expect(listenerA).not.toHaveBeenCalled();
    expect(listenerB).toHaveBeenCalledTimes(1);

    store.setDraft(keyA, "A");
    expect(listenerA).toHaveBeenCalledTimes(1);
    expect(listenerB).toHaveBeenCalledTimes(1);

    // 同值更新：无变化、无通知、快照引用不变
    const snapshot = store.get(keyA);
    store.setDraft(keyA, "A");
    expect(listenerA).toHaveBeenCalledTimes(1);
    expect(store.get(keyA)).toBe(snapshot);

    unsubscribeA();
    store.setDraft(keyA, "A2");
    expect(listenerA).toHaveBeenCalledTimes(1);
  });

  it("drop 清掉该 key 并通知订阅者，再读回到新会话默认值", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    const listener = vi.fn();
    store.setDraft(key, "待清");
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

// ============================================================
// C07：附件批次 + 未决 Codex 发送身份（跨卸载重挂的共享 store 语义）
// ============================================================

/** 附件条目夹具（默认就绪且已有落盘路径）。 */
function pendingAttachment(id: string, over: Partial<PendingAttachment> = {}): PendingAttachment {
  return {
    id,
    name: `${id}.bin`,
    isImage: false,
    status: "ready",
    path: `/tmp/${id}.bin`,
    ...over,
  };
}

/** 未决发送身份夹具。 */
type EpochPendingSend = WorkspacePendingSend & { pairingEpoch: number };

function pendingSend(actionId: string, over: Partial<EpochPendingSend> = {}): EpochPendingSend {
  return {
    actionId,
    pairingEpoch: currentPairingEpoch(),
    payload: `载荷 ${actionId}`,
    draftVersion: 1,
    attachmentIds: [],
    createdAt: 1,
    ...over,
  };
}

describe("store：C07 附件批次与未决发送身份", () => {
  it("默认无附件/无未决动作；setPendingSend 同 actionId+载荷不通知，clearPendingSendIfAction 只清匹配动作", () => {
    const store = createWorkspaceStore();
    const keyA = workspaceKey("https://host", SESSION_A);
    const keyB = workspaceKey("https://host", SESSION_B);
    const listener = vi.fn();
    store.subscribe(keyA, listener);

    expect(store.get(keyA).attachments).toEqual([]);
    expect(store.get(keyA).attachmentVersion).toBe(0);
    expect(store.get(keyA).pendingSend).toBeNull();

    const first = pendingSend("act-1");
    store.setPendingSend(keyA, first);
    expect(store.get(keyA).pendingSend).toEqual(first);
    expect(listener).toHaveBeenCalledTimes(1);

    // 同一 actionId + 同一载荷：不换引用、不再通知（动作建立时重复写入不刷屏）
    const snapshot = store.get(keyA);
    store.setPendingSend(keyA, pendingSend("act-1"));
    expect(store.get(keyA)).toBe(snapshot);
    expect(listener).toHaveBeenCalledTimes(1);

    // 不同 actionId：实际变化 → 通知
    const second = pendingSend("act-2");
    store.setPendingSend(keyA, second);
    expect(store.get(keyA).pendingSend).toEqual(second);
    expect(listener).toHaveBeenCalledTimes(2);

    // 迟到结果只清与它同 actionId 的未决身份：不匹配 → 原样保留
    store.clearPendingSendIfAction(keyA, "act-1");
    expect(store.get(keyA).pendingSend).toEqual(second);
    expect(listener).toHaveBeenCalledTimes(2);

    store.clearPendingSendIfAction(keyA, "act-2");
    expect(store.get(keyA).pendingSend).toBeNull();
    expect(listener).toHaveBeenCalledTimes(3);

    // 按 key 隔离：A 的身份绝不作用于 B
    store.setPendingSend(keyA, first);
    store.setPendingSend(keyB, second);
    store.clearPendingSendIfAction(keyB, first.actionId);
    expect(store.get(keyB).pendingSend).toEqual(second);
    expect(store.get(keyA).pendingSend).toEqual(first);
  });

  it("setAttachments 同值不推版本；实际增删/状态变化推 attachmentVersion 并通知", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    const listener = vi.fn();
    store.subscribe(key, listener);

    store.setAttachments(key, [
      pendingAttachment("a"),
      pendingAttachment("b", { status: "uploading" }),
    ]);
    expect(store.get(key).attachmentVersion).toBe(1);
    expect(store.get(key).attachments.map((a) => a.id)).toEqual(["a", "b"]);
    expect(listener).toHaveBeenCalledTimes(1);

    // 同值（新对象、字段逐一相等）：不换引用、不推版本、不通知
    const snapshot = store.get(key);
    store.setAttachments(key, [
      pendingAttachment("a"),
      pendingAttachment("b", { status: "uploading" }),
    ]);
    expect(store.get(key)).toBe(snapshot);
    expect(store.get(key).attachmentVersion).toBe(1);
    expect(listener).toHaveBeenCalledTimes(1);

    // 实际变化（在传 → 失败）：版本前移
    store.setAttachments(key, (prev) =>
      prev.map((a) => (a.id === "b" ? { ...a, status: "failed", error: "断了" } : a))
    );
    expect(store.get(key).attachmentVersion).toBe(2);
    expect(store.get(key).attachments[1]).toMatchObject({ id: "b", status: "failed" });
    expect(listener).toHaveBeenCalledTimes(2);
  });

  it("clearSubmittedAttachments 只删给定 ID：新加/在途附件保留；无匹配不推版本", () => {
    const store = createWorkspaceStore();
    const key = workspaceKey("https://host", SESSION_A);
    const listener = vi.fn();
    store.subscribe(key, listener);

    // 提交批次 = 就绪 A；等待期新加 B（在途）、C（就绪）
    store.setAttachments(key, [
      pendingAttachment("a"),
      pendingAttachment("b", { status: "uploading", path: undefined }),
      pendingAttachment("c"),
    ]);
    expect(store.get(key).attachmentVersion).toBe(1);
    listener.mockClear();

    store.clearSubmittedAttachments(key, ["a", "not-there"]);
    expect(store.get(key).attachments.map((a) => a.id)).toEqual(["b", "c"]);
    expect(store.get(key).attachmentVersion).toBe(2);
    expect(listener).toHaveBeenCalledTimes(1);

    // 在途 B 不被清（只有显式给定 ID 才删）；空列表/无匹配都不产生新版本
    store.clearSubmittedAttachments(key, []);
    store.clearSubmittedAttachments(key, ["not-there"]);
    expect(store.get(key).attachments.map((a) => a.id)).toEqual(["b", "c"]);
    expect(store.get(key).attachmentVersion).toBe(2);
    expect(listener).toHaveBeenCalledTimes(1);

    // 新加 A'（同名不同 ID）不受旧 A 的清理影响
    store.setAttachments(key, (prev) => [...prev, pendingAttachment("a-2")]);
    store.clearSubmittedAttachments(key, ["a"]);
    expect(store.get(key).attachments.map((a) => a.id)).toEqual(["b", "c", "a-2"]);
  });
});

// 拟议新增接口：配对代际在动作开始时冻结，store 在写入时校验当前代际；
// key 与 expectedActionId 共同限定所有权。false 表示 CAS 未命中且完全无副作用。
// 结算数据来自当前 pendingSend，不能由迟到回执提供可伪造的草稿版本/附件 ID。
interface AtomicPendingStore extends WorkspaceStore {
  // 仅当前代际且工作区无锁时建立动作；已持锁的后继必须走 transferPendingSend。
  beginPendingSend(key: string, pending: WorkspacePendingSend): boolean;
  // not_sent 结算产生的 A 专属一次性凭据，仅可在原工作区和配对代际消费。
  beginAfterNotSent(
    key: string,
    pairingEpoch: number,
    oldId: string,
    replacement: WorkspacePendingSend
  ): boolean;
  // 明确未送达后的用户显式重试：CAS 替换原动作，使用新提交的冻结草稿和附件。
  replacePendingSend(
    key: string,
    pairingEpoch: number,
    expectedActionId: string,
    replacement: WorkspacePendingSend
  ): boolean;
  settlePendingSend(
    key: string,
    pairingEpoch: number,
    expectedActionId: string,
    outcome: "confirmed" | "not_sent",
    retryActionId?: string
  ): boolean;
  transferPendingSend(
    key: string,
    pairingEpoch: number,
    expectedActionId: string,
    successor: EpochPendingSend
  ): boolean;
}

function atomicFixture() {
  const store = createWorkspaceStore() as AtomicPendingStore;
  const key = workspaceKey("https://host", SESSION_A);
  const otherKey = workspaceKey("https://host", SESSION_B);
  store.setDraft(key, "原稿");
  store.setAttachments(key, [pendingAttachment("submitted"), pendingAttachment("later")]);
  const original = pendingSend("original", {
    draftVersion: store.get(key).draftVersion,
    attachmentIds: ["submitted"],
  });
  store.setPendingSend(key, original);
  store.setDraft(otherKey, "另一工作区");
  store.setAttachments(otherKey, [pendingAttachment("submitted")]);
  store.setPendingSend(otherKey, original);
  const seen: WorkspaceState[] = [];
  const otherListener = vi.fn();
  store.subscribe(key, () => seen.push(store.get(key)));
  store.subscribe(otherKey, otherListener);
  return { store, key, otherKey, original, seen, otherListener, epoch: currentPairingEpoch() };
}

describe("store：C07 原子建立未决发送", () => {
  it("当前代际且无锁时建立动作，一次通知且不影响其他工作区", () => {
    const store = createWorkspaceStore() as AtomicPendingStore;
    const key = workspaceKey("https://host", SESSION_A);
    const otherKey = workspaceKey("https://host", SESSION_B);
    const pending = pendingSend("first");
    const before = store.get(key);
    const other = store.get(otherKey);
    const seen: WorkspaceState[] = [];
    const otherListener = vi.fn();
    store.subscribe(key, () => seen.push(store.get(key)));
    store.subscribe(otherKey, otherListener);
    expect(store.beginPendingSend(key, pending)).toBe(true);
    expect(seen).toEqual([{ ...before, pendingSend: pending }]);
    expect(store.get(otherKey)).toBe(other);
    expect(otherListener).not.toHaveBeenCalled();
  });

  it("旧代际不能在无锁工作区创建动作", () => {
    const store = createWorkspaceStore() as AtomicPendingStore;
    const key = workspaceKey("https://host", SESSION_A);
    const pending = pendingSend("stale");
    const before = store.get(key);
    const listener = vi.fn();
    store.subscribe(key, listener);
    advancePairingEpoch();
    expect(store.beginPendingSend(key, pending)).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(listener).not.toHaveBeenCalled();
  });

  it("同 key 已有在途或未知动作时，新动作不能无条件覆盖", () => {
    const { store, key, seen } = atomicFixture();
    const before = store.get(key);
    expect(store.beginPendingSend(key, pendingSend("second"))).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });

  it("仅匹配原动作及代际的显式转移可以替换锁", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    const successor = pendingSend("successor");
    expect(store.transferPendingSend(key, epoch, "wrong-action", successor)).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
    expect(store.transferPendingSend(key, epoch, original.actionId, successor)).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0].pendingSend).toMatchObject({
      actionId: successor.actionId,
      pairingEpoch: epoch,
      draftVersion: original.draftVersion,
      attachmentIds: original.attachmentIds,
    });
  });

  it("旧代际不能转移同 key 同 actionId 的现有锁", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    advancePairingEpoch();
    expect(store.transferPendingSend(key, epoch, original.actionId, pendingSend("successor"))).toBe(
      false
    );
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });
});

describe("store：C07 not_sent 后的一次性重试凭据", () => {
  it("A 结算释放后可用 A 凭据建立 B，采用本次新提交并只通知一次", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent")).toBe(true);
    store.setDraft(key, "重试的新稿");
    store.setAttachments(key, [pendingAttachment("new")]);
    const before = store.get(key);
    const replacement = pendingSend("retry-b", {
      draftVersion: before.draftVersion,
      attachmentIds: ["new"],
    });
    seen.length = 0;
    expect(store.beginAfterNotSent(key, epoch, original.actionId, replacement)).toBe(true);
    expect(seen).toEqual([{ ...before, pendingSend: replacement }]);
  });

  it("B 已创建后重复使用 A 凭据失败，不覆盖 B 或通知", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent")).toBe(true);
    expect(store.beginAfterNotSent(key, epoch, original.actionId, pendingSend("retry-b"))).toBe(
      true
    );
    const before = store.get(key);
    seen.length = 0;
    expect(store.beginAfterNotSent(key, epoch, original.actionId, pendingSend("retry-c"))).toBe(
      false
    );
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });

  it.each(["confirmed", "not_sent"] as const)(
    "B 已以 %s 结算后，即使槽为空也不能再次消费 A 凭据",
    (outcome) => {
      const { store, key, original, seen, epoch } = atomicFixture();
      expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent")).toBe(true);
      expect(store.beginAfterNotSent(key, epoch, original.actionId, pendingSend("retry-b"))).toBe(
        true
      );
      expect(store.settlePendingSend(key, epoch, "retry-b", outcome)).toBe(true);
      const before = store.get(key);
      expect(before.pendingSend).toBeNull();
      seen.length = 0;
      expect(store.beginAfterNotSent(key, epoch, original.actionId, pendingSend("retry-c"))).toBe(
        false
      );
      expect(store.get(key)).toBe(before);
      expect(seen).toHaveLength(0);
    }
  );

  it("其他工作区不能消费 A 凭据，原工作区仍能消费", () => {
    const { store, key, otherKey, original, seen, otherListener, epoch } = atomicFixture();
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent")).toBe(true);
    // 另一工作区无锁，排除被已有锁拒绝而掩盖跨 key 消费。
    store.clearPendingSendIfAction(otherKey, original.actionId);
    const otherBefore = store.get(otherKey);
    seen.length = 0;
    otherListener.mockClear();
    expect(
      store.beginAfterNotSent(otherKey, epoch, original.actionId, pendingSend("retry-b"))
    ).toBe(false);
    expect(store.get(otherKey)).toBe(otherBefore);
    expect(otherListener).not.toHaveBeenCalled();
    expect(seen).toHaveLength(0);
    expect(store.beginAfterNotSent(key, epoch, original.actionId, pendingSend("retry-b"))).toBe(
      true
    );
  });

  it("旧配对代际不能消费 A 凭据，即使工作区槽为空", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent")).toBe(true);
    const before = store.get(key);
    const replacement = pendingSend("retry-b");
    seen.length = 0;
    advancePairingEpoch();
    expect(store.beginAfterNotSent(key, epoch, original.actionId, replacement)).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });

  it("新配对代际不能消费旧代际 A 的凭据，即使 key 与 actionId 相同", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent")).toBe(true);
    const before = store.get(key);
    seen.length = 0;
    const currentEpoch = advancePairingEpoch();
    expect(
      store.beginAfterNotSent(key, currentEpoch, original.actionId, pendingSend("retry-b"))
    ).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });
});

function successorOutcome(epoch: number, delivery: "accepted" | "not_sent"): WorkspaceSendOutcome {
  return {
    pairingEpoch: epoch,
    originalActionId: "original",
    actionId: "successor-b",
    queued: false,
    receipt: {
      actionId: "successor-b",
      delivery,
      route: "desktop_ipc",
      turnId: null,
      envelopeId: null,
      reasonCode: null,
    },
  };
}

describe("store：C07 人工继续后继终态", () => {
  it.each(["parent", "successor"] as const)(
    "持有 %s 时 accepted 原子结算原版本与附件并保存终态；新动作后重复回执无效",
    (owner) => {
      const { store, key, original, seen, epoch } = atomicFixture();
      if (owner === "successor") {
        expect(
          store.transferPendingSend(
            key,
            epoch,
            original.actionId,
            pendingSend("successor-b", {
              resumedFrom: original.actionId,
            })
          )
        ).toBe(true);
      }
      const before = store.get(key);
      const outcome = successorOutcome(epoch, "accepted");
      seen.length = 0;
      expect(store.settleSuccessor(key, outcome)).toBe(true);
      expect(seen).toHaveLength(1);
      expect(seen[0]).toMatchObject({
        pendingSend: null,
        sendOutcome: outcome,
        draft: "",
        draftVersion: before.draftVersion + 1,
        attachmentVersion: before.attachmentVersion + 1,
      });
      expect(seen[0].attachments.map((item) => item.id)).toEqual(["later"]);
      expect(store.beginPendingSend(key, pendingSend("action-c"))).toBe(true);
      const afterC = store.get(key);
      seen.length = 0;
      expect(store.settleSuccessor(key, outcome)).toBe(false);
      expect(store.get(key)).toBe(afterC);
      expect(seen).toHaveLength(0);
    }
  );

  it.each(["parent", "successor"] as const)(
    "持有 %s 时 not_sent 一次通知保留草稿附件并保存 B 终态；新动作后重复回执无效",
    (owner) => {
      const { store, key, original, seen, epoch } = atomicFixture();
      if (owner === "successor") {
        expect(
          store.transferPendingSend(
            key,
            epoch,
            original.actionId,
            pendingSend("successor-b", {
              resumedFrom: original.actionId,
            })
          )
        ).toBe(true);
      }
      const before = store.get(key);
      const outcome = successorOutcome(epoch, "not_sent");
      seen.length = 0;
      expect(store.settleSuccessor(key, outcome)).toBe(true);
      expect(seen).toEqual([{ ...before, pendingSend: null, sendOutcome: outcome }]);
      expect(store.beginPendingSend(key, pendingSend("action-c"))).toBe(true);
      const afterC = store.get(key);
      seen.length = 0;
      expect(store.settleSuccessor(key, outcome)).toBe(false);
      expect(store.get(key)).toBe(afterC);
      expect(seen).toHaveLength(0);
    }
  );

  it("accepted 保留后改新版本草稿和后来附件，只清原提交附件", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    expect(
      store.transferPendingSend(
        key,
        epoch,
        original.actionId,
        pendingSend("successor-b", {
          resumedFrom: original.actionId,
        })
      )
    ).toBe(true);
    store.setDraft(key, "新稿");
    store.setAttachments(key, (items) => [...items, pendingAttachment("new")]);
    const before = store.get(key);
    seen.length = 0;
    expect(store.settleSuccessor(key, successorOutcome(epoch, "accepted"))).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0].draft).toBe("新稿");
    expect(seen[0].draftVersion).toBe(before.draftVersion);
    expect(seen[0].attachments.map((item) => item.id)).toEqual(["later", "new"]);
  });

  it.each(["wrong-parent", "wrong-successor", "wrong-receipt", "old-epoch"] as const)(
    "%s 不匹配时拒绝结算且零通知",
    (mismatch) => {
      const { store, key, original, seen, epoch } = atomicFixture();
      expect(
        store.transferPendingSend(
          key,
          epoch,
          original.actionId,
          pendingSend("successor-b", {
            resumedFrom: original.actionId,
          })
        )
      ).toBe(true);
      const outcome = successorOutcome(epoch, "accepted");
      if (mismatch === "wrong-parent") outcome.originalActionId = "other-parent";
      if (mismatch === "wrong-successor") outcome.actionId = "other-successor";
      if (mismatch === "wrong-receipt" && outcome.receipt)
        outcome.receipt.actionId = "other-successor";
      if (mismatch === "old-epoch") advancePairingEpoch();
      const before = store.get(key);
      seen.length = 0;
      expect(store.settleSuccessor(key, outcome)).toBe(false);
      expect(store.get(key)).toBe(before);
      expect(seen).toHaveLength(0);
    }
  );
});

describe("store：C07 人工继续后继未送达的凭据归属", () => {
  it("以 A 所有权原子释放锁并把一次性凭据交给 B，A 无权消费", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent", "successor-b")).toBe(
      true
    );
    expect(seen).toEqual([{ ...before, pendingSend: null }]);
    const unlocked = store.get(key);
    seen.length = 0;
    expect(store.beginAfterNotSent(key, epoch, original.actionId, pendingSend("retry-c"))).toBe(
      false
    );
    expect(store.get(key)).toBe(unlocked);
    expect(seen).toHaveLength(0);
    expect(store.beginAfterNotSent(key, epoch, "successor-b", pendingSend("retry-c"))).toBe(true);
    expect(seen).toHaveLength(1);
    expect(store.get(key).pendingSend?.actionId).toBe("retry-c");
    expect(store.settlePendingSend(key, epoch, "retry-c", "confirmed")).toBe(true);
    const settled = store.get(key);
    seen.length = 0;
    expect(store.beginAfterNotSent(key, epoch, "successor-b", pendingSend("retry-d"))).toBe(false);
    expect(store.get(key)).toBe(settled);
    expect(seen).toHaveLength(0);
  });

  it("错 owner 不能释放 A 或给 B 建立凭据", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    expect(store.settlePendingSend(key, epoch, "wrong-owner", "not_sent", "successor-b")).toBe(
      false
    );
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
    expect(store.settlePendingSend(key, epoch, original.actionId, "confirmed")).toBe(true);
    const settled = store.get(key);
    seen.length = 0;
    expect(store.beginAfterNotSent(key, epoch, "successor-b", pendingSend("retry-c"))).toBe(false);
    expect(store.get(key)).toBe(settled);
    expect(seen).toHaveLength(0);
  });

  it("旧配对代际不能释放 A 或给 B 建立凭据", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    advancePairingEpoch();
    expect(store.settlePendingSend(key, epoch, original.actionId, "not_sent", "successor-b")).toBe(
      false
    );
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
    expect(store.beginAfterNotSent(key, epoch, "successor-b", pendingSend("retry-c"))).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });
});

describe("store：C07 明确未送达后的显式重试", () => {
  it("一次 CAS 从 A 交接到 B，保留本次新提交的草稿版本和附件且无空锁", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    store.setDraft(key, "用户修改后的稿");
    store.setAttachments(key, [
      pendingAttachment("new"),
      pendingAttachment("uploading", {
        status: "uploading",
        path: undefined,
      }),
    ]);
    const before = store.get(key);
    const replacement = pendingSend("retry-b", {
      draftVersion: before.draftVersion,
      attachmentIds: ["new"],
    });
    expect(replacement.draftVersion).not.toBe(original.draftVersion);
    expect(replacement.attachmentIds).not.toEqual(original.attachmentIds);
    seen.length = 0;

    expect(store.replacePendingSend(key, epoch, original.actionId, replacement)).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toEqual({ ...before, pendingSend: replacement });
    expect(seen.every((snapshot) => snapshot.pendingSend !== null)).toBe(true);
  });

  it("旧 action 的重试交接失败，保留 A 及整个工作区快照", () => {
    const { store, key, seen, epoch } = atomicFixture();
    const before = store.get(key);
    expect(store.replacePendingSend(key, epoch, "old-action", pendingSend("retry-b"))).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });

  it("旧配对代际的重试交接失败，保留 A 及整个工作区快照", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    const replacement = pendingSend("retry-b");
    advancePairingEpoch();
    expect(store.replacePendingSend(key, epoch, original.actionId, replacement)).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });

  it("替换动作代际不匹配时校验失败，保留 A 及整个工作区快照", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    const replacement = pendingSend("retry-b", { pairingEpoch: epoch - 1 });
    expect(store.replacePendingSend(key, epoch, original.actionId, replacement)).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });

  it("当前代际不能替换留存在同 key 同 actionId 的旧代际 A", () => {
    const { store, key, original, seen } = atomicFixture();
    const before = store.get(key);
    const currentEpoch = advancePairingEpoch();
    expect(
      store.replacePendingSend(key, currentEpoch, original.actionId, pendingSend("retry-b"))
    ).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(seen).toHaveLength(0);
  });
});

describe("store：C07 原子结算与后继转移", () => {
  it("confirmed 一次通知同时清原版本草稿、原附件和锁，其他工作区不变", () => {
    const { store, key, otherKey, seen, otherListener, epoch } = atomicFixture();
    const before = store.get(key);
    const other = store.get(otherKey);
    expect(store.settlePendingSend(key, epoch, "original", "confirmed")).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toBe(store.get(key));
    expect(seen[0]).toMatchObject({
      draft: "",
      draftVersion: before.draftVersion + 1,
      attachmentVersion: before.attachmentVersion + 1,
      pendingSend: null,
    });
    expect(seen[0].attachments.map((a) => a.id)).toEqual(["later"]);
    expect(store.get(otherKey)).toBe(other);
    expect(otherListener).not.toHaveBeenCalled();
  });

  it("confirmed 保留编辑后又改回同文的新版草稿和后加在途附件", () => {
    const { store, key, seen, epoch } = atomicFixture();
    store.setDraft(key, "修改");
    store.setDraft(key, "原稿");
    store.setAttachments(key, (prev) => [
      ...prev,
      pendingAttachment("uploading", { status: "uploading", path: undefined }),
    ]);
    const before = store.get(key);
    seen.length = 0;
    expect(store.settlePendingSend(key, epoch, "original", "confirmed")).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0].draft).toBe("原稿");
    expect(seen[0].draftVersion).toBe(before.draftVersion);
    expect(seen[0].attachments.map((a) => a.id)).toEqual(["later", "uploading"]);
    expect(seen[0].pendingSend).toBeNull();
  });

  it("not_sent 一次通知仅释放锁，原稿、附件和版本均不变", () => {
    const { store, key, seen, epoch } = atomicFixture();
    const before = store.get(key);
    expect(store.settlePendingSend(key, epoch, "original", "not_sent")).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toEqual({ ...before, pendingSend: null });
    expect(seen[0].attachments).toBe(before.attachments);
  });

  it("转移继承原动作冻结版本和附件，仅通知一次且不出现空锁", () => {
    const { store, key, original, seen, epoch } = atomicFixture();
    const before = store.get(key);
    const successor = pendingSend("successor", {
      draftVersion: original.draftVersion + 42,
      attachmentIds: ["later", "forged"],
    });
    expect(store.transferPendingSend(key, epoch, "original", successor)).toBe(true);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toEqual({
      ...before,
      pendingSend: {
        ...successor,
        draftVersion: original.draftVersion,
        attachmentIds: original.attachmentIds,
      },
    });
    expect(seen.every((snapshot) => snapshot.pendingSend !== null)).toBe(true);
  });

  it.each(["confirmed", "not_sent"] as const)(
    "旧动作的 %s 结算与转移均零副作用，重复结算也无副作用",
    (outcome) => {
      const { store, key, seen, epoch } = atomicFixture();
      const successor = pendingSend("successor");
      expect(store.transferPendingSend(key, epoch, "original", successor)).toBe(true);
      seen.length = 0;
      const before = store.get(key);
      expect(store.settlePendingSend(key, epoch, "original", outcome)).toBe(false);
      expect(store.transferPendingSend(key, epoch, "original", pendingSend("intruder"))).toBe(
        false
      );
      expect(store.get(key)).toBe(before);
      expect(seen).toHaveLength(0);
      expect(store.settlePendingSend(key, epoch, "successor", outcome)).toBe(true);
      seen.length = 0;
      const settled = store.get(key);
      expect(store.settlePendingSend(key, epoch, "successor", outcome)).toBe(false);
      expect(store.get(key)).toBe(settled);
      expect(seen).toHaveLength(0);
    }
  );

  it.each(["confirmed", "not_sent"] as const)(
    "留存旧代际动作时，即使传入当前代际也拒绝 %s 结算",
    (outcome) => {
      const { store, key, otherKey, original, seen, otherListener, epoch } = atomicFixture();
      expect(original.pairingEpoch).toBe(epoch);
      const before = store.get(key);
      const other = store.get(otherKey);
      const currentEpoch = advancePairingEpoch();
      expect(currentEpoch).not.toBe(original.pairingEpoch);
      expect(store.settlePendingSend(key, currentEpoch, original.actionId, outcome)).toBe(false);
      expect(store.get(key)).toBe(before);
      expect(store.get(otherKey)).toBe(other);
      expect(seen).toHaveLength(0);
      expect(otherListener).not.toHaveBeenCalled();
    }
  );

  it("留存旧代际动作时，即使传入当前代际也拒绝后继转移", () => {
    const { store, key, otherKey, original, seen, otherListener, epoch } = atomicFixture();
    expect(original.pairingEpoch).toBe(epoch);
    const before = store.get(key);
    const other = store.get(otherKey);
    const currentEpoch = advancePairingEpoch();
    const successor = pendingSend("successor", { pairingEpoch: currentEpoch });
    expect(store.transferPendingSend(key, currentEpoch, original.actionId, successor)).toBe(false);
    expect(store.get(key)).toBe(before);
    expect(store.get(otherKey)).toBe(other);
    expect(seen).toHaveLength(0);
    expect(otherListener).not.toHaveBeenCalled();
  });

  it.each(["confirmed", "not_sent"] as const)(
    "旧配对代际的 %s 结算及后继转移均零副作用，即使 key 和 actionId 相同",
    (outcome) => {
      const { store, key, otherKey, seen, otherListener, epoch } = atomicFixture();
      const before = store.get(key);
      const other = store.get(otherKey);
      advancePairingEpoch();
      expect(store.settlePendingSend(key, epoch, "original", outcome)).toBe(false);
      expect(store.transferPendingSend(key, epoch, "original", pendingSend("successor"))).toBe(
        false
      );
      expect(store.get(key)).toBe(before);
      expect(store.get(otherKey)).toBe(other);
      expect(seen).toHaveLength(0);
      expect(otherListener).not.toHaveBeenCalled();
    }
  );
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

it("终端防重记录随工作区和配对代际隔离，旧回执不能写入新作用域", () => {
  const store = createWorkspaceStore();
  const a = workspaceKey("host", SESSION_A);
  const b = workspaceKey("host", SESSION_B);
  const epoch = currentPairingEpoch();
  const old = store.terminalReceipts(a, "A", epoch);
  old.setUnknown("original");
  expect(store.terminalReceipts(b, "B", epoch).snapshot().unknown).toBeNull();
  expect(store.terminalReceipts(a, "A", epoch).snapshot().unknown).toBe("original");
  const next = store.terminalReceipts(a, "A", epoch + 1);
  old.setUnknown("late");
  expect(next.snapshot().unknown).toBeNull();
  next.setUnknown("fresh");
  store.drop(a);
  expect(store.terminalReceipts(a, "A", epoch + 1).snapshot().unknown).toBeNull();
});
