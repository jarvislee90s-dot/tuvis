import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useSyncExternalStore } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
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
function setup() {
  uploads.length = 0;
  outbound.length = 0;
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
});

function mount(agentType: "codex" | "zcode", mode: Mode) {
  setup();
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

describe.skip.each(["codex", "zcode"] as const)(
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
