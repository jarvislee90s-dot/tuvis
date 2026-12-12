import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useSyncExternalStore } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import CodexQueuePanel from "@/mobile/CodexQueuePanel";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { bindWorkspaceSend, createWorkspaceStore } from "@/mobile/workspace-state";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
import type { Session } from "@/types/session";

const SID = "session_0000000000000000000000000000000a";
const KEY = "host|workspace-attachment";
const PATH = "/tmp/project/.tuvis-attachments/example.png";
const uploads: string[] = [];
const outbound: Array<{ action: { text: string }; text: string }> = [];

class UploadXhr {
  upload = { onprogress: null };
  onload: ((event: ProgressEvent) => void) | null = null;
  onerror = null;
  onabort: (() => void) | null = null;
  status = 200;
  responseText = JSON.stringify({ path: PATH, size: 1 });
  open(_method: string, url: string) {
    uploads.push(url);
  }
  setRequestHeader() {}
  send() {
    this.onload?.(new ProgressEvent("load"));
  }
  abort() {
    this.onabort?.();
  }
}

const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200 });
const flag = { enabled: true, reasonCode: null };
function setup(agentType: "codex" | "zcode") {
  uploads.length = 0;
  outbound.length = 0;
  // C04：上传/发送身份 fail-closed（host_required / agent_type_required）——
  // 夹具必须显式预置已确认主机与会话工具登记，否则上传根本发不出去，
  // 会让「按钮禁用 → uploads=0」的断言被 host_required 掩盖。
  installConfirmedTarget({ sessions: [[SID, agentType]] });
  vi.stubGlobal("XMLHttpRequest", UploadXhr);
  vi.stubGlobal("EventSource", undefined);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/zcode/connection"))
        return json({ state: "paired", generation: 3, reasonCode: null, deviceLabel: "test" });
      if (url.includes("/zcode/session?"))
        return json({
          sessionId: SID,
          generation: 3,
          revision: 1,
          ready: true,
          pending: [],
          control: { activeWorks: [] },
          selection: null,
          capabilities: {
            send: flag,
            singleSelect: flag,
            multiSelect: flag,
            freeText: flag,
            interrupt: flag,
            approvalReply: flag,
            model: flag,
            thoughtLevel: flag,
          },
        });
      if (url.includes("/zcode/actions") && init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        outbound.push(body);
        return json({
          actionId: body.actionId,
          sessionId: SID,
          generation: 3,
          state: "accepted",
          reasonCode: null,
        });
      }
      if (url.includes("/session-send-info"))
        return json({
          injectable: true,
          channels: ["headless_codex_queue"],
          visibility: "realtime",
        });
      if (url.includes("/session-send") && init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        outbound.push(body);
        return json({ status: "codex_queued", actionId: body.actionId, position: 1 });
      }
      if (url.includes("/codex/queue")) return json({ actions: [], blockedReasonCode: null });
      if (url.includes("/codex/thread"))
        return json({
          threadId: "thread-1",
          revision: 1,
          stale: false,
          availability: "controllable",
          capabilities: {
            send: true,
            state: true,
            command: true,
            permissions: false,
            blockingInput: true,
          },
          runtimeStatus: "idle",
          contentState: "ready",
          messages: [],
          truncated: false,
          pending: [],
        });
      if (url.includes("/session-messages"))
        return json({ hostId: "test-confirmed-host", messages: [], truncated: false });
      if (url.includes("/session-files"))
        return json({ hostId: "test-confirmed-host", files: [], truncated: false });
      if (url.includes("/session-subagents")) return json({ subagents: [] });
      if (url.includes("/session-question")) return json({ available: false, questions: [] });
      if (url.includes("/session-queue")) return json({ hostId: "test-confirmed-host", items: [] });
      return json({});
    })
  );
}

function session(agentType: "codex" | "zcode"): Session {
  return {
    id: SID,
    agentType,
    projectName: "project",
    projectPath: "/tmp/project",
    title: "test",
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-10-20T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
  };
}

type Mode = "degraded" | "complete" | "standalone";
function Harness({
  agentType,
  mode,
  store,
}: {
  agentType: "codex" | "zcode";
  mode: Mode;
  store: ReturnType<typeof createWorkspaceStore>;
}) {
  const subscribe = useCallback((cb: () => void) => store.subscribe(KEY, cb), [store]);
  const snapshot = useCallback(() => store.get(KEY), [store]);
  const workspace = useSyncExternalStore(subscribe, snapshot);
  const binding = React.useMemo(() => bindWorkspaceSend(store, KEY), [store]);
  const draftProps = {
    workspace,
    onWorkspaceChange: (patch: Parameters<typeof store.update>[1]) => store.update(KEY, patch),
    onDraftChange: (value: Parameters<typeof store.setDraft>[1]) => store.setDraft(KEY, value),
    onClearSubmittedDraft: (version: number) => store.clearDraftIfVersion(KEY, version),
  };
  const props =
    mode === "standalone"
      ? {}
      : mode === "degraded"
        ? draftProps
        : {
            ...draftProps,
            onAttachmentsChange: (value: Parameters<typeof store.setAttachments>[1]) =>
              store.setAttachments(KEY, value),
            onClearSubmittedAttachments: (ids: readonly string[]) =>
              store.clearSubmittedAttachments(KEY, ids),
            onPendingSendChange: (value: Parameters<typeof store.setPendingSend>[1]) =>
              store.setPendingSend(KEY, value),
            workspaceSendBinding: binding,
          };
  return (
    <SessionDetail session={session(agentType)} onBack={() => {}} workspaceKey={KEY} {...props} />
  );
}

import * as React from "react";
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

function mount(agentType: "codex" | "zcode", mode: Mode) {
  setup(agentType);
  const store = createWorkspaceStore();
  store.setDraft(KEY, "原始草稿");
  store.setAttachments(KEY, [
    { id: "existing", name: "existing.png", isImage: true, status: "ready", path: PATH },
  ]);
  render(<Harness agentType={agentType} mode={mode} store={store} />);
  return store;
}

const ids = (agentType: "codex" | "zcode") => ({
  draft: agentType === "zcode" ? "zcode-draft" : "composer-input",
  send: agentType === "zcode" ? "zcode-send" : "composer-send",
  file: agentType === "zcode" ? "zcode-attachment-input" : "attach-file-input",
});

describe.each(["codex", "zcode"] as const)(
  "SessionDetail %s: workspace degraded read/binding consistency requires SessionDetail.tsx, blocked by concurrent ownership",
  (agentType) => {
    it("保留外部草稿的编辑和已有附件的显示", async () => {
      const store = mount(agentType, "degraded");
      const input = await screen.findByTestId(ids(agentType).draft);
      expect(input).toHaveValue("原始草稿");
      fireEvent.change(input, { target: { value: "编辑后" } });
      expect(store.get(KEY).draft).toBe("编辑后");
      expect(await screen.findByText(/existing\.png/)).toBeVisible();
    });
    it("禁止上传附件", async () => {
      mount(agentType, "degraded");
      await screen.findByTestId(ids(agentType).draft);
      const button =
        agentType === "zcode"
          ? screen.queryByTestId("zcode-attach")
          : document.querySelector<HTMLButtonElement>(".composer-attachment-button");
      if (button) expect(button).toBeDisabled();
      expect(uploads).toHaveLength(0);
    });
    it("禁止删除已有附件", async () => {
      const store = mount(agentType, "degraded");
      await screen.findByTestId(ids(agentType).draft);
      const button =
        agentType === "zcode"
          ? screen.queryByTestId("zcode-attachment-remove")
          : screen.queryByRole("button", { name: /existing\.png/ });
      if (button) expect(button).toBeDisabled();
      expect(store.get(KEY).attachments).toHaveLength(1);
    });
    it("禁止发送草稿", async () => {
      mount(agentType, "degraded");
      await screen.findByTestId(ids(agentType).draft);
      const button = screen.queryByTestId(ids(agentType).send);
      if (button) expect(button).toBeDisabled();
      expect(outbound).toHaveLength(0);
    });
    /**
     * **T05 / Blocker 2**：外部绑定不完整（partial）时，恢复面板可以只读展示外部
     * 原动作，但「人工继续（POST resume）/重试（新动作）/核对（只读）」里的写入口
     * 必须全部被主权门挡住——不允许绕过原槽直接 POST。
     */
    it("partial 时恢复面板只读：人工继续/重试零 POST", async () => {
      if (agentType !== "codex") return;
      setup(agentType);
      const store = createWorkspaceStore();
      store.setDraft(KEY, "外部原稿");
      store.setPendingSend(KEY, {
        actionId: "act-partial-unknown",
        pairingEpoch: currentPairingEpoch(),
        phase: "unknown",
        payload: "外部原稿",
        draftVersion: 1,
        attachmentIds: [],
        createdAt: Date.now(),
      });
      // 只读核对返回「未解决」→ 面板才提供人工继续入口（写入口本身必须被主权门挡住）。
      const inner = vi.mocked(fetch).getMockImplementation();
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          if (String(input).includes("/codex/action/verify"))
            return json({
              actionId: "act-partial-unknown",
              stage: "settled",
              outcome: "unresolved",
              turnId: null,
              runLimitReleased: false,
              reasonCode: null,
              verifiedAt: 0,
            });
          return inner ? inner(input, init) : json({});
        })
      );
      render(<Harness agentType="codex" mode="degraded" store={store} />);
      await screen.findByTestId("composer-input");
      expect(await screen.findByTestId("codex-recovery-panel")).toBeTruthy();
      const writes = () =>
        vi.mocked(fetch).mock.calls.filter(([, init]) => (init?.method ?? "GET") !== "GET");
      // 核对（只读）→ 结论 unresolved → 出现「人工继续」入口。
      fireEvent.click(screen.getByTestId("codex-recovery-check"));
      await waitFor(() => expect(screen.queryByTestId("codex-recovery-resend")).not.toBeNull());
      const writesBefore = writes().length;
      // 人工继续（面板自己的 POST resume）在 partial 下不得发出。
      fireEvent.click(screen.getByTestId("codex-recovery-resend"));
      fireEvent.click(await screen.findByTestId("codex-recovery-resend-confirm"));
      await new Promise((resolve) => setTimeout(resolve, 30));
      expect(writes().length).toBe(writesBefore);
      expect(outbound).toHaveLength(0);
      // 无结论时的「重试」入口（若在场）同样零写。
      const retry = screen.queryByTestId("codex-recovery-retry");
      if (retry !== null) fireEvent.click(retry);
      await new Promise((resolve) => setTimeout(resolve, 30));
      expect(writes().length).toBe(writesBefore);
      expect(outbound).toHaveLength(0);
    });

    /**
     * **T05 / Blocker 2**：写主权未证时，Codex 队列面板的**所有**写入口
     * （取回编辑 / 撤回 / 解除屏障 / 恢复队列 / 插队）都必须零请求。
     */
    it("partial 时 Codex 队列面板只读：五个写入口零请求", async () => {
      if (agentType !== "codex") return;
      const writes: Array<{ method: string; path: string }> = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = new URL(String(input), "http://localhost");
          const method = init?.method ?? "GET";
          if (method !== "GET") writes.push({ method, path: url.pathname });
          if (url.pathname === "/m/api/v1/codex/queue")
            return json({
              actions: [
                {
                  actionId: "act-q1",
                  state: "queued",
                  position: 1,
                  receipt: null,
                  textPreview: "队列消息",
                },
              ],
              blockedReasonCode: "compat_outstanding",
              blockedActionIds: ["act-q1"],
              canInterrupt: true,
              queuePaused: true,
              queuePauseReason: "interrupted",
              queuePauseToken: "token-1",
            });
          return json({});
        })
      );
      render(<CodexQueuePanel sessionId={SID} readOnly onEditDraft={() => {}} />);
      await screen.findByTestId("codex-queue-panel");
      expect(screen.getByTestId("codex-queue-toggle")).toHaveAttribute("aria-expanded", "true");
      // 解除屏障（armed 两段）
      fireEvent.click(screen.getByTestId("codex-queue-force-continue"));
      const forceYes = screen.queryByTestId("codex-queue-force-yes");
      if (forceYes !== null) fireEvent.click(forceYes);
      // 恢复队列
      fireEvent.click(screen.getByTestId("codex-queue-resume"));
      // 取回编辑 / 撤回 / 插队
      fireEvent.click(screen.getByTestId("codex-queue-edit-act-q1"));
      const editYes = screen.queryByTestId("codex-queue-edit-confirm-yes-act-q1");
      if (editYes !== null) fireEvent.click(editYes);
      fireEvent.click(screen.getByTestId("codex-queue-retract-act-q1"));
      fireEvent.click(screen.getByTestId("codex-queue-prioritize-act-q1"));
      const prioYes = screen.queryByTestId("codex-queue-prioritize-yes-act-q1");
      if (prioYes !== null) fireEvent.click(prioYes);
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(writes).toEqual([]);
    });

    /**
     * **T05 / Blocker 2（依赖）**：同一实例从可写降级为只读后，闭包必须读到新的
     * readOnly——否则会沿用可写处理器继续发请求。这里先以可写挂载，再 rerender
     * 为只读后点击/确认五个写入口，断言零请求（不是直接以只读挂载）。
     */
    it("同一队列面板由可写降级为只读后：点击/确认零请求", async () => {
      if (agentType !== "codex") return;
      const writes: Array<{ method: string; path: string }> = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = new URL(String(input), "http://localhost");
          const method = init?.method ?? "GET";
          if (method !== "GET") writes.push({ method, path: url.pathname });
          if (url.pathname === "/m/api/v1/codex/queue")
            return json({
              actions: [
                {
                  actionId: "act-q1",
                  state: "queued",
                  position: 1,
                  receipt: null,
                  textPreview: "队列消息",
                },
              ],
              blockedReasonCode: "compat_outstanding",
              blockedActionIds: ["act-q1"],
              canInterrupt: true,
              queuePaused: true,
              queuePauseReason: "interrupted",
              queuePauseToken: "token-1",
            });
          return json({});
        })
      );
      const view = render(<CodexQueuePanel sessionId={SID} onEditDraft={() => {}} />);
      await screen.findByTestId("codex-queue-panel");
      expect(screen.getByTestId("codex-queue-toggle")).toHaveAttribute("aria-expanded", "true");
      // 可写 → 只读（同一实例）
      view.rerender(<CodexQueuePanel sessionId={SID} readOnly onEditDraft={() => {}} />);
      fireEvent.click(screen.getByTestId("codex-queue-force-continue"));
      const forceYes = screen.queryByTestId("codex-queue-force-yes");
      if (forceYes !== null) fireEvent.click(forceYes);
      fireEvent.click(screen.getByTestId("codex-queue-resume"));
      fireEvent.click(screen.getByTestId("codex-queue-edit-act-q1"));
      fireEvent.click(screen.getByTestId("codex-queue-retract-act-q1"));
      fireEvent.click(screen.getByTestId("codex-queue-prioritize-act-q1"));
      const prioYes = screen.queryByTestId("codex-queue-prioritize-yes-act-q1");
      if (prioYes !== null) fireEvent.click(prioYes);
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(writes).toEqual([]);
    });

    /**
     * **T05（第六轮 Major 1）**：批量解除屏障只在入口查一次 readOnly 是不够的——
     * 第一笔在途时绑定降级为 partial（readOnly=true），返回后不得继续 POST 后续 ID。
     */
    it("批量解除：第一笔在途时降级只读，返回后不继续 POST", async () => {
      if (agentType !== "codex") return;
      const posts: string[] = [];
      let releaseFirst: ((response: Response) => void) | null = null;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = new URL(String(input), "http://localhost");
          const method = init?.method ?? "GET";
          if (url.pathname === "/m/api/v1/codex/queue")
            return json({
              actions: [],
              blockedReasonCode: "compat_outstanding",
              blockedActionIds: ["act-1", "act-2"],
              canInterrupt: true,
              queuePaused: false,
              queuePauseReason: null,
              queuePauseToken: null,
            });
          if (method === "POST" && url.pathname === "/m/api/v1/codex/queue/force-continue") {
            posts.push(String(JSON.parse(String(init?.body ?? "{}")).actionId));
            if (releaseFirst === null) {
              // 第一笔挂起：模拟在途期间降级。
              return new Promise<Response>((resolve) => {
                releaseFirst = resolve;
              });
            }
            return json({ actionId: "act-2", state: "queued", position: 1, receipt: null });
          }
          return json({});
        })
      );
      const view = render(<CodexQueuePanel sessionId={SID} onEditDraft={() => {}} />);
      await screen.findByTestId("codex-queue-panel");
      expect(screen.getByTestId("codex-queue-toggle")).toHaveAttribute("aria-expanded", "true");
      fireEvent.click(screen.getByTestId("codex-queue-force-continue"));
      fireEvent.click(await screen.findByTestId("codex-queue-force-yes"));
      await waitFor(() => expect(posts).toHaveLength(1));
      // 第一笔在途 → 降级为只读。**时序断言**：rerender 与放行放在同一同步块里，
      // 被动 effect 来不及运行；只有 layout effect（提交阶段）同步镜像能挡住下一笔。
      view.rerender(<CodexQueuePanel sessionId={SID} readOnly onEditDraft={() => {}} />);
      expect(releaseFirst).not.toBeNull();
      releaseFirst?.(json({ actionId: "act-1", state: "queued", position: 1, receipt: null }));
      await new Promise((resolve) => setTimeout(resolve, 60));
      expect(posts).toHaveLength(1);
    });

    it("批量解除已完成后再降级：再次点击零 POST", async () => {
      if (agentType !== "codex") return;
      const posts: string[] = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = new URL(String(input), "http://localhost");
          const method = init?.method ?? "GET";
          if (url.pathname === "/m/api/v1/codex/queue")
            return json({
              actions: [],
              blockedReasonCode: "compat_outstanding",
              blockedActionIds: ["act-1", "act-2"],
              canInterrupt: true,
              queuePaused: false,
              queuePauseReason: null,
              queuePauseToken: null,
            });
          if (method === "POST" && url.pathname === "/m/api/v1/codex/queue/force-continue") {
            posts.push(String(JSON.parse(String(init?.body ?? "{}")).actionId));
            return json({ actionId: "act", state: "queued", position: 1, receipt: null });
          }
          return json({});
        })
      );
      const view = render(<CodexQueuePanel sessionId={SID} onEditDraft={() => {}} />);
      await screen.findByTestId("codex-queue-panel");
      expect(screen.getByTestId("codex-queue-toggle")).toHaveAttribute("aria-expanded", "true");
      fireEvent.click(screen.getByTestId("codex-queue-force-continue"));
      fireEvent.click(await screen.findByTestId("codex-queue-force-yes"));
      await waitFor(() => expect(posts).toHaveLength(2));
      // 批次完成后降级：再次点击（确认链）不得再发。
      view.rerender(<CodexQueuePanel sessionId={SID} readOnly onEditDraft={() => {}} />);
      const cont = screen.queryByTestId("codex-queue-force-continue");
      if (cont !== null) fireEvent.click(cont);
      const yes = screen.queryByTestId("codex-queue-force-yes");
      if (yes !== null) fireEvent.click(yes);
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(posts).toHaveLength(2);
    });

    /**
     * **T05（第六轮 Major 2）**：standalone Codex 没有已证主机时不得拿持久写权，
     * 组件入口必须零 POST（生产恒由 /host 冻结主机）。
     */
    it("standalone Codex 无已证主机：组件入口零 POST", async () => {
      if (agentType !== "codex") return;
      setup(agentType);
      // 清掉 setup 预置的已确认主机 → 无目标证明。
      resetConfirmedTarget();
      const store = createWorkspaceStore();
      render(<Harness agentType="codex" mode="standalone" store={store} />);
      fireEvent.change(await screen.findByTestId("composer-input"), {
        target: { value: "no host send" },
      });
      const send = screen.getByTestId("composer-send");
      await waitFor(() => expect(send).toBeEnabled());
      fireEvent.click(send);
      await new Promise((resolve) => setTimeout(resolve, 60));
      expect(outbound).toHaveLength(0);
    });

    it.each(["complete", "standalone"] as const)("%s 模式上传并发送附件", async (mode) => {
      mount(agentType, mode);
      const { draft, send, file } = ids(agentType);
      fireEvent.change(await screen.findByTestId(draft), { target: { value: "hello" } });
      if (agentType === "zcode") fireEvent.click(screen.getByTestId("zcode-attach"));
      fireEvent.change(screen.getByTestId(file), {
        target: { files: [new File(["x"], "example.png", { type: "image/png" })] },
      });
      await waitFor(() =>
        expect(uploads.some((url) => url.includes("/session-attachment"))).toBe(true)
      );
      await waitFor(() => expect(screen.getByText(/example\.png/)).toBeVisible());
      await waitFor(() => expect(screen.getByTestId(send)).toBeEnabled());
      fireEvent.click(screen.getByTestId(send));
      await waitFor(() => expect(outbound).toHaveLength(1));
      expect(agentType === "zcode" ? outbound[0].action.text : outbound[0].text).toContain(PATH);
    });
  }
);
