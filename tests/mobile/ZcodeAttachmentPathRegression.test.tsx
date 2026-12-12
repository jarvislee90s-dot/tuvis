import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import { ZCODE_ACTIONS_PATH } from "@/lib/api/zcodeControl";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";

const SID = "session_0000000000000000000000000000000a";
const validPath = "/tmp/project/.tuvis-attachments/image.png";
let uploadResponses: unknown[] = [];

class UploadXhr {
  upload = { onprogress: null };
  onload: ((event: ProgressEvent) => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 200;
  responseText = "";
  open() {}
  setRequestHeader() {}
  send() {
    this.responseText = JSON.stringify(uploadResponses.shift());
    this.onload?.(new ProgressEvent("load"));
  }
  abort() {
    this.onabort?.();
  }
}

const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });

// C04 / C-1：附件上传需完整目标身份（主机 + 工具）；未确认时按契约 fail-closed。
beforeEach(() => installConfirmedTarget({ sessions: [[SID, "zcode"]] }));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  uploadResponses = [];
});

it.each([
  ["缺失", { size: 1 }],
  ["空串", { path: "", size: 1 }],
  ["空白", { path: "  \t ", size: 1 }],
])("上传成功响应的 path %s 时失败附件不会被在途发送成功清除", async (_label, invalidResponse) => {
  uploadResponses = [{ path: validPath, size: 1 }, invalidResponse];
  vi.stubGlobal("XMLHttpRequest", UploadXhr);
  vi.stubGlobal("EventSource", undefined);
  let accept!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => {
    accept = resolve;
  });
  const actions: { actionId: string; action: { kind: string; text: string } }[] = [];
  const flag = { enabled: true, reasonCode: null };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith("/m/api/v1/zcode/connection"))
        return json({ state: "paired", generation: 3, reasonCode: null, deviceLabel: "Synthetic" });
      if (url.startsWith("/m/api/v1/zcode/session?"))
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
      if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
        actions.push(JSON.parse(String(init.body)));
        return pending;
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/project" />);
  await screen.findByTestId("zcode-draft");
  const upload = (name: string) => {
    fireEvent.click(screen.getByTestId("zcode-attach"));
    fireEvent.change(screen.getByTestId("zcode-attachment-input"), {
      target: { files: [new File(["x"], name, { type: "image/png" })] },
    });
  };
  upload("valid.png");
  await waitFor(() =>
    expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready")
  );
  const send = screen.getByTestId("zcode-send");
  await waitFor(() => expect(send).toBeEnabled());
  fireEvent.click(send);
  await waitFor(() => expect(actions).toHaveLength(1));
  expect(actions[0].action.kind).toBe("send");
  expect(actions[0].action.text).toContain(validPath);

  upload("invalid.png");
  await waitFor(() =>
    expect(screen.getAllByTestId("zcode-attachment")[1]).toHaveAttribute("data-status", "failed")
  );
  await act(async () => {
    accept(
      json({
        actionId: actions[0].actionId,
        sessionId: SID,
        generation: 3,
        state: "accepted",
        reasonCode: null,
      })
    );
    await pending;
  });
  await waitFor(() => expect(screen.getAllByTestId("zcode-attachment")).toHaveLength(1));
  expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "failed");
});
