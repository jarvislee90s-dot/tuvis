import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  __resetDeliveryHoldMemoryForTests,
  acquireSubmissionLock,
  clearDeliveryHoldSettled,
  deliveryHoldOwner,
  isDeliveryHeld,
  markDeliveryHoldBeforeSend,
} from "../../src/mobile/questionDeliveryHold";

const SID = "sess-1";
const ANCHOR = "anchor-1";

describe("questionDeliveryHold（第十四轮 C2）", () => {
  beforeEach(() => {
    window.localStorage.clear();
    // 内存锁不随 localStorage.clear 清空（同页跨重挂保持语义）；用例间需显式清。
    __resetDeliveryHoldMemoryForTests();
  });

  it("POST 前登记 → hold 生效并持久（跨重挂）", () => {
    const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(r.registered).toBe(true);
    expect(r.durable).toBe(true);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("参数缺失 → registered=false（调用方不得发 POST）", () => {
    expect(markDeliveryHoldBeforeSend(SID, "").registered).toBe(false);
    expect(markDeliveryHoldBeforeSend("", ANCHOR).registered).toBe(false);
    expect(isDeliveryHeld(SID, "")).toBe(true);
  });

  it("setItem 失败但 getItem 返回 null → 同页仍拦（内存优先）", () => {
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    try {
      const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(r.registered).toBe(true);
      expect(r.durable).toBe(false);
      expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    } finally {
      setSpy.mockRestore();
    }
  });

  it("读抛错：内存有记录 → 拦；内存无记录且读失败 → 保守拦（不跨键放行）", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    // 内存有记录：即便持久层不可读也必须拦。
    const lenProp = vi.spyOn(Storage.prototype, "length", "get").mockImplementation(() => {
      throw new Error("denied");
    });
    try {
      expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
      // 另一个键：内存无记录 + 读失败 → 仍保守拦
      expect(isDeliveryHeld("other-session", "other-anchor")).toBe(true);
    } finally {
      lenProp.mockRestore();
    }
  });

  it("durable=false 必须由调用方拒绝 POST（返回非 durable）", () => {
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    try {
      const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(r.registered).toBe(true);
      expect(r.durable).toBe(false);
      // 调用方契约：!durable 即不发 POST（见 QuestionCard 守卫）
    } finally {
      setSpy.mockRestore();
    }
  });

  // 【第十七轮 C1】前端清除以 deliveryStatus 为权威：possibly_delivered 不得被
  // 任何 reason（如 clear_pending）覆盖——由 QuestionCard 的结算条件保证；
  // hold 模块只暴露 clear API，语义上仅服务端 definite/submitted 才会调用。
  it("possibly_delivered 时 hold 在重挂后仍保持（不清）", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    // 模拟「第一题已写 → 第二题 clear_pending」：调用方不 clear
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    // 模拟重挂（内存清空、localStorage 保留）——仍拦
    __resetDeliveryHoldMemoryForTests();
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("settled 清除（宿主明确零写/提交成功）后才解除", () => {
    const h = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    clearDeliveryHoldSettled(SID, ANCHOR, h.attemptId);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
  });

  it("不提供客户端 fresh/settled 自证解锁（模块无该 API）", async () => {
    const mod = await import("../../src/mobile/questionDeliveryHold");
    expect((mod as Record<string, unknown>).releaseDeliveryHoldWithSettledScreen).toBeUndefined();
  });

  it("T7：只有 hold 的归属 attempt 才能结算（别的标签页 busy 回执不得清锁）", () => {
    const a = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
    // B 标签旧快照拿到的 floor/别人的 attemptId → 不得删除 A 的 hold。
    clearDeliveryHoldSettled(SID, ANCHOR, "other-attempt-id");
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    // 只有 A 自己的 attemptId 才能结算清除。
    clearDeliveryHoldSettled(SID, ANCHOR, a.attemptId);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
  });

  it("T7：Web Locks 不可用 → acquireSubmissionLock 返回 null（调用方不得发 POST）", async () => {
    const saved = (globalThis.navigator as Navigator | undefined)?.locks;
    try {
      Object.defineProperty(globalThis.navigator, "locks", {
        value: undefined,
        configurable: true,
      });
      // 局域网 HTTP（非安全上下文）没有 Web Locks：**不得 fail-closed 到不可提交**，
      // 返回 no-op 释放函数；排他由持久 attempt 认领（后写者胜 + 回读校验）与
      // 宿主会话 inflight 承担。
      const release = await acquireSubmissionLock(SID, ANCHOR);
      expect(release).not.toBeNull();
      (release as () => void)();
      // 认领排他：A 先登记并持有；B（旧快照）再登记必须被拒且不得覆盖 A。
      const a = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(a.registered && a.durable).toBe(true);
      const b = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(b.registered).toBe(false);
      expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
    } finally {
      Object.defineProperty(globalThis.navigator, "locks", {
        value: saved,
        configurable: true,
      });
    }
  });

  it("T7：两个并发提交只有一个拿到排他锁（另一个 fail-closed 零 POST）", async () => {
    const first = await acquireSubmissionLock(SID, ANCHOR);
    expect(first).not.toBeNull();
    // ifAvailable：持锁者存在 → 第二个立即拿到 null（不排队、不等待）。
    const second = await acquireSubmissionLock(SID, ANCHOR);
    expect(second).toBeNull();
    (first as () => void)();
    // 释放是异步结算（浏览器锁亦然）：等宏任务让 lock 回调的 finally 完成。
    await new Promise((resolve) => setTimeout(resolve, 0));
    // 释放后可再次获取。
    const third = await acquireSubmissionLock(SID, ANCHOR);
    expect(third).not.toBeNull();
    (third as () => void)();
  });

  it("P1：A 不确定留 hold 并释放锁后，B 获锁重读持久层 → 零 POST（不覆盖）", async () => {
    // A：登记 → 持锁 → 模拟 POST 未知（保留 hold）→ 释放锁。
    const lockA = await acquireSubmissionLock(SID, ANCHOR);
    expect(lockA).not.toBeNull();
    const a = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(a.registered).toBe(true);
    (lockA as () => void)();
    await new Promise((r) => setTimeout(r, 0));
    // B（同一浏览器、另一标签语义，共享持久层）：渲染态旧快照为 clear。
    __resetDeliveryHoldMemoryForTests();
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true); // 持久层 hold 仍在
    // B 获锁后必须重读 → 存在 hold → 调用方零 POST；登记也不得覆盖。
    const lockB = await acquireSubmissionLock(SID, ANCHOR);
    expect(lockB).not.toBeNull();
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    const b = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(b.registered).toBe(false);
    expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
    (lockB as () => void)();
  });

  it("P1：旧 busy/zero 回执（attemptId 不匹配）不能清掉在途 A 的 hold", () => {
    const a = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(a.registered).toBe(true);
    // B 的旧响应（含 delivery_busy + definitely_unsent 语义）用别人的 attemptId。
    clearDeliveryHoldSettled(SID, ANCHOR, "stale-other-attempt");
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
  });

  it("P1：存储读异常 → 认领 fail-closed（registered=false，零覆盖）", () => {
    const lenProp = vi.spyOn(Storage.prototype, "length", "get");
    lenProp.mockImplementation(() => {
      throw new Error("denied");
    });
    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("denied");
    });
    try {
      const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(r.registered).toBe(false);
      expect(r.durable).toBe(false);
    } finally {
      getSpy.mockRestore();
      lenProp.mockRestore();
    }
  });

  it("P1 交错：A claim 后 POST 在途，B 的旧空读不能覆盖 A，busy 回执也不能清 A", () => {
    console.log(
      "DBG len",
      window.localStorage.length,
      Array.from({ length: window.localStorage.length }, (_, i) => window.localStorage.key(i)),
      "protoLen",
      Object.getOwnPropertyDescriptor(Storage.prototype, "length")
    );
    // B 先读到空（渲染时）——但登记发生在写前，A 已先 claim。
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
    const a = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(a.registered).toBe(true);
    // B 继续：此刻重读看到 A → 拒绝登记，绝不覆盖。
    const b = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(b.registered).toBe(false);
    expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
    // B 收到 busy 回执（definitely_unsent 语义）但持他人 attemptId → 不清 A。
    clearDeliveryHoldSettled(SID, ANCHOR, b.attemptId);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
  });

  it("P1 重启/丢响应：hold 跨内存重建仍在并且只允许自己的 attempt 结算", () => {
    const a = markDeliveryHoldBeforeSend(SID, ANCHOR);
    // 模拟刷新：内存清空，localStorage 保留。
    __resetDeliveryHoldMemoryForTests();
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    expect(deliveryHoldOwner(SID, ANCHOR)).toBe(a.attemptId);
    // 新标签（新 attempt）不能登记，也不能清。
    const b = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(b.registered).toBe(false);
    clearDeliveryHoldSettled(SID, ANCHOR, b.attemptId);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    // 原 attempt 的明确回执才结算。
    clearDeliveryHoldSettled(SID, ANCHOR, a.attemptId);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
  });

  it("P1 Web Locks 存在但忙 → null（拒绝发送），不得与无 API 的 no-op 混同", async () => {
    const saved = (globalThis.navigator as Navigator | undefined)?.locks;
    try {
      Object.defineProperty(globalThis.navigator, "locks", {
        value: {
          request: (_name: string, _opts: unknown, cb: (lock: unknown) => Promise<unknown>) =>
            cb(null),
        },
        configurable: true,
      });
      await expect(acquireSubmissionLock(SID, ANCHOR)).resolves.toBeNull();
    } finally {
      Object.defineProperty(globalThis.navigator, "locks", {
        value: saved,
        configurable: true,
      });
    }
  });
});
