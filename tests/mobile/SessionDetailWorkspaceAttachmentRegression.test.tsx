import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useSyncExternalStore } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { bindWorkspaceSend, createWorkspaceStore } from "@/mobile/workspace-state";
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
      if (url.includes("/session-messages")) return json({ messages: [], truncated: false });
      if (url.includes("/session-files")) return json({ files: [], truncated: false });
      if (url.includes("/session-subagents")) return json({ subagents: [] });
      if (url.includes("/session-question")) return json({ available: false, questions: [] });
      if (url.includes("/session-queue")) return json({ items: [] });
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

type Mode = "complete-draft" | "partial" | "complete";
function Harness({ agentType, mode }: { agentType: "codex" | "zcode"; mode: Mode }) {
  const [store] = React.useState(createWorkspaceStore);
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
    mode === "partial"
      ? { workspace }
      : mode === "complete-draft"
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
    <SessionDetail
      session={session(agentType)}
      onBack={() => {}}
      workspaceKey={KEY}
      {...(props as React.ComponentProps<typeof SessionDetail>)}
    />
  );
}

/** 完整外部绑定形态（store 由用例持有，便于断言写入目标）。 */
function CompleteHarness({
  agentType,
  store,
}: {
  agentType: "codex" | "zcode";
  store: ReturnType<typeof createWorkspaceStore>;
}) {
  const subscribe = useCallback((cb: () => void) => store.subscribe(KEY, cb), [store]);
  const snapshot = useCallback(() => store.get(KEY), [store]);
  const workspace = useSyncExternalStore(subscribe, snapshot);
  const binding = React.useMemo(() => bindWorkspaceSend(store, KEY), [store]);
  return (
    <SessionDetail
      session={session(agentType)}
      onBack={() => {}}
      workspaceKey={KEY}
      workspace={workspace}
      onWorkspaceChange={(patch: Parameters<typeof store.update>[1]) => store.update(KEY, patch)}
      onDraftChange={(value: Parameters<typeof store.setDraft>[1]) => store.setDraft(KEY, value)}
      onClearSubmittedDraft={(version: number) => store.clearDraftIfVersion(KEY, version)}
      onAttachmentsChange={(value: Parameters<typeof store.setAttachments>[1]) =>
        store.setAttachments(KEY, value)
      }
      onClearSubmittedAttachments={(ids: readonly string[]) =>
        store.clearSubmittedAttachments(KEY, ids)
      }
      onPendingSendChange={(value: Parameters<typeof store.setPendingSend>[1]) =>
        store.setPendingSend(KEY, value)
      }
      workspaceSendBinding={binding}
    />
  );
}

import * as React from "react";
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

describe.each(["codex", "zcode"] as const)(
  "SessionDetail %s: workspace degraded read/binding consistency requires SessionDetail.tsx, blocked by concurrent ownership",
  (agentType) => {
    // **I9 证据用例**：complete 形态下附件写入目标必须是**外部工作区 store**
    // （`attachmentStoreIdentity` 与 `sendBinding` 同源），而不是内建 fallback。
    // 可观察形式：上传完成后外部 store 里真的多出该条目；若写进了内建 store，
    // 外部快照仍是空的。
    it("complete 形态上传写入外部工作区 store（attachmentStoreIdentity 同源）", async () => {
      setup(agentType);
      const store = createWorkspaceStore();
      render(<CompleteHarness agentType={agentType} store={store} />);
      const inputId = agentType === "zcode" ? "zcode-draft" : "composer-input";
      const fileId = agentType === "zcode" ? "zcode-attachment-input" : "attach-file-input";
      fireEvent.change(await screen.findByTestId(inputId), { target: { value: "hello" } });
      if (agentType === "zcode") fireEvent.click(screen.getByTestId("zcode-attach"));
      fireEvent.change(screen.getByTestId(fileId), {
        target: { files: [new File(["x"], "proof.png", { type: "image/png" })] },
      });
      await waitFor(() =>
        expect(store.get(KEY).attachments.some((item) => item.name === "proof.png")).toBe(true)
      );
    });

    /**
     * **T05 / Blocker 2**：`complete-draft`（只有草稿四件套）与 `partial`（只有
     * 快照）都不是完整外部绑定。写入主权未证时附件只读、发送禁用——绝不退回
     * 无绑定直发去架空外部原槽，也不上传无法按原批次清理的附件。
     */
    it.each(["complete-draft", "partial"] as const)(
      "%s props（外部绑定不完整）附件与发送一律只读、零出站",
      async (mode) => {
        setup(agentType);
        render(<Harness agentType={agentType} mode={mode} />);
        const inputId = agentType === "zcode" ? "zcode-draft" : "composer-input";
        const sendId = agentType === "zcode" ? "zcode-send" : "composer-send";
        fireEvent.change(await screen.findByTestId(inputId), { target: { value: "hello" } });
        // 只读态：入口可能被禁用，也可能整块不渲染——两者都算「不可新增附件」。
        if (agentType === "zcode") {
          const attach = screen.queryByTestId("zcode-attach");
          if (attach !== null) expect(attach).toBeDisabled();
        } else {
          const attach = document.querySelector<HTMLButtonElement>(".composer-attachment-button");
          if (attach !== null) expect(attach).toBeDisabled();
        }
        expect(screen.getByTestId(sendId)).toBeDisabled();
        fireEvent.click(screen.getByTestId(sendId));
        await act(async () => {
          await Promise.resolve();
        });
        expect(uploads).toHaveLength(0);
        expect(outbound).toHaveLength(0);
      }
    );

    it("complete props 上传后显示附件并携带路径发送", async () => {
      setup(agentType);
      render(<Harness agentType={agentType} mode="complete" />);
      const inputId = agentType === "zcode" ? "zcode-draft" : "composer-input";
      const fileId = agentType === "zcode" ? "zcode-attachment-input" : "attach-file-input";
      const sendId = agentType === "zcode" ? "zcode-send" : "composer-send";
      fireEvent.change(await screen.findByTestId(inputId), { target: { value: "hello" } });
      if (agentType === "zcode") fireEvent.click(screen.getByTestId("zcode-attach"));
      fireEvent.change(screen.getByTestId(fileId), {
        target: { files: [new File(["x"], "example.png", { type: "image/png" })] },
      });
      await waitFor(() =>
        expect(uploads.some((url) => url.includes("/session-attachment"))).toBe(true)
      );
      if (agentType === "zcode") {
        await waitFor(
          () =>
            expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready"),
          { timeout: 2000 }
        );
        expect(screen.getByTestId("zcode-attachment")).toHaveTextContent("example.png");
      } else {
        await screen.findByText("example.png", {}, { timeout: 2000 });
      }
      await waitFor(() => expect(screen.getByTestId(sendId)).toBeEnabled());
      fireEvent.click(screen.getByTestId(sendId));
      await waitFor(() => expect(outbound).toHaveLength(1));
      const text = agentType === "zcode" ? outbound[0].action.text : outbound[0].text;
      expect(text).toContain(PATH);
    });
  }
);
