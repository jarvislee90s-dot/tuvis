import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import OpenCodeQuestionGroupCard from "@/mobile/OpenCodeQuestionGroupCard";
import {
  actionAnchorStorageKey,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "non-send-anchor-failure";
const permission = {
  kind: "permission",
  id: "permission-1",
  title: "审批请求",
  decisions: ["once", "reject"],
  context_token: "ctx",
};
const form = {
  kind: "form" as const,
  id: "form-1",
  title: "问题",
  context_token: "ctx",
  state: "unknown",
  fields: [
    {
      key: "q1",
      title: "答案",
      required: true,
      kind: { kind: "text" as const, custom: true, options: [] },
    },
  ],
};
let posts: string[];
let failedWrites: string[];
let idle: boolean;

beforeEach(() => {
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  posts = [];
  failedWrites = [];
  idle = false;
  const setItem = Storage.prototype.setItem;
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
    if (key === actionAnchorStorageKey(sessionId)) {
      failedWrites.push(key);
      throw new DOMException("quota exceeded", "QuotaExceededError");
    }
    return setItem.call(this, key, value);
  });
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "confirm",
    vi.fn(() => true)
  );
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST") {
        posts.push(url);
        return new Promise<Response>(() => {});
      }
      const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });
      if (url.includes("/opencode/view"))
        return json({
          sessionId,
          bindingToken: "binding-1",
          routeVersion: 1,
          revision: 1,
          complete: true,
          readCapabilities: { readAgents: true },
          capabilities: Object.fromEntries(
            ["send", "permission_once", "permission_reject", "stop_session", "set_agent"].map(
              (key) => [key, { allowed: true, evidence: "contract", reasonCode: null }]
            )
          ),
          operationDecisions: Object.fromEntries(
            ["send", "permission_once", "permission_reject", "stop_session", "set_agent"].map(
              (key) => [key, { compatibility: "supported", allowed: true, reasonCode: null }]
            )
          ),
          messages: [],
          pending: idle ? [] : [permission],
          inbox: [],
          runtimeState: idle ? "ready" : "running",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      if (url.includes("/opencode/agents"))
        return json({
          current: "build",
          options: [
            { id: "build", name: "Build" },
            { id: "plan", name: "Plan" },
          ],
        });
      if (url.includes("/opencode/outbox"))
        return json({ sessionId, revision: 0, paused: false, items: [] });
      return json({});
    })
  );
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetActionAnchorMemoryForTests();
  sessionStorage.clear();
  MockEventSource.reset();
});

async function expectBlockedWithNotice() {
  await waitFor(() => expect(failedWrites.length).toBeGreaterThan(0));
  expect.soft(posts).toEqual([]);
  await waitFor(() =>
    expect(
      screen.getByText(/无法保存|存储.*失败|storage.*(unavailable|failed)|unable to (save|store)/i)
    ).toBeVisible()
  );
}

describe("非发送动作恢复锚写入失败", () => {
  it("审批写后校验读取失败时阻止 POST，恢复存储后允许重试", async () => {
    vi.mocked(Storage.prototype.setItem).mockRestore();
    const setItem = Storage.prototype.setItem;
    const getItem = Storage.prototype.getItem;
    let failVerification = false;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
      setItem.call(this, key, value);
      if (key === actionAnchorStorageKey(sessionId)) failVerification = true;
    });
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (this: Storage, key) {
      if (key === actionAnchorStorageKey(sessionId) && failVerification) {
        failVerification = false;
        throw new Error("verification read failed");
      }
      return getItem.call(this, key);
    });

    render(<OpenCodeNativePanel sessionId={sessionId} />);
    fireEvent.click((await screen.findAllByTestId("native-decision"))[0]);
    await waitFor(() =>
      expect(
        screen.getByText(
          /无法保存|存储.*失败|storage.*(unavailable|failed)|unable to (save|store)/i
        )
      ).toBeVisible()
    );
    expect(posts).toEqual([]);
    vi.mocked(Storage.prototype.setItem).mockRestore();
    fireEvent.click((await screen.findAllByTestId("native-decision"))[0]);
    await waitFor(() => expect(posts).toHaveLength(1));
  });

  it("审批时阻止业务 POST 并提示存储失败", async () => {
    render(<OpenCodeNativePanel sessionId={sessionId} />);
    fireEvent.click((await screen.findAllByTestId("native-decision"))[0]);
    await expectBlockedWithNotice();
  });

  it("提交问答时阻止业务 POST 并提示存储失败", async () => {
    render(
      <OpenCodeQuestionGroupCard
        sessionId={sessionId}
        bindingToken="binding-1"
        form={form}
        onChanged={vi.fn()}
      />
    );
    fireEvent.change(screen.getByTestId("opencode-q-text"), { target: { value: "回答" } });
    fireEvent.click(screen.getByTestId("opencode-q-submit"));
    await expectBlockedWithNotice();
  });

  it("停止时阻止业务 POST 并提示存储失败", async () => {
    render(<OpenCodeNativePanel sessionId={sessionId} />);
    const button = await screen.findByTestId("native-stop");
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await expectBlockedWithNotice();
  });

  it("切模式时阻止业务 POST 并提示存储失败", async () => {
    idle = true;
    render(<OpenCodeNativePanel sessionId={sessionId} />);
    fireEvent.change(await screen.findByTestId("native-mode-select"), {
      target: { value: "plan" },
    });
    const button = screen.getByTestId("native-mode-switch");
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await expectBlockedWithNotice();
  });
});
