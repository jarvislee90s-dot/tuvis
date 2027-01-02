import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import type { PublicNativeView } from "@/mobile/opencodeNativeApi";

vi.mock("@/mobile/opencodeNativeApi", async () => {
  const actual = await vi.importActual<typeof import("@/mobile/opencodeNativeApi")>(
    "@/mobile/opencodeNativeApi"
  );
  return {
    ...actual,
    fetchOpenCodeView: vi.fn(),
    fetchOpenCodeAgents: vi.fn(),
    fetchOpenCodeSessionActions: vi.fn(),
    fetchNativeOutbox: vi.fn(),
    submitOpenCodeAction: vi.fn(),
    retryOpenCodeBindingKey: vi.fn(),
  };
});

import {
  fetchNativeOutbox,
  fetchOpenCodeAgents,
  fetchOpenCodeSessionActions,
  fetchOpenCodeView,
  retryOpenCodeBindingKey,
  submitOpenCodeAction,
} from "@/mobile/opencodeNativeApi";

function baseView(overrides: Partial<PublicNativeView> = {}): PublicNativeView {
  return {
    messageIds: {},
    sessionId: "ses_mac_1",
    bindingToken: "bind_mac_1",
    bindingRequired: false,
    desktopBound: true,
    revision: 1,
    complete: true,
    capabilities: {},
    readCapabilities: {
      readAgents: false,
      readActionList: false,
      readOutbox: false,
      verifyAction: false,
      confirmUnknown: false,
      reselect: false,
      reconnectCommand: false,
    },
    messages: [],
    pending: [],
    inbox: [],
    runtimeState: "idle",
    permissionRules: [],
    permissionRulesKnown: true,
    files: {},
    toolCallIds: {},
    route: "opencode_native",
    capabilityRevision: "cap-v1-mac-1",
    operationDecisions: {},
    ...overrides,
  };
}

describe("OpenCode macOS admission & diagnostics", () => {
  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    sessionStorage.clear();
    vi.clearAllMocks();
    if (typeof HTMLDialogElement !== "undefined") {
      HTMLDialogElement.prototype.showModal = function () {
        this.setAttribute("open", "");
      };
      HTMLDialogElement.prototype.close = function () {
        this.removeAttribute("open");
      };
    }
    vi.mocked(fetchOpenCodeAgents).mockResolvedValue({ current: null, options: [] });
    vi.mocked(fetchOpenCodeSessionActions).mockResolvedValue([]);
    vi.mocked(fetchNativeOutbox).mockResolvedValue({
      sessionId: "ses_mac_1",
      revision: 1,
      paused: false,
      items: [],
    });
  });

  afterEach(() => {
    cleanup();
  });

  it("macOS 只读态且缺 operationDecisions 时零写入口且零 POST", async () => {
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        operationDecisions: undefined,
        macosAdmissionEvidence: {
          observerState: "ready",
          h02Applicable: true,
          verificationState: "verified",
          bridgeState: "available",
        },
      })
    );
    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    await waitFor(() => expect(fetchOpenCodeView).toHaveBeenCalled());
    expect(screen.queryByTestId("native-send")).toBeNull();
    expect(screen.queryByTestId("native-attach")).toBeNull();
    expect(submitOpenCodeAction).not.toHaveBeenCalled();
  });

  it("未验证构建展示专属文案且不要求反复重绑，同时标注需要 H02 原窗确认", async () => {
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        routeReasonCode: "OC_GATE_SEMANTICS_UNPROVEN",
        macosAdmissionEvidence: {
          observerState: "pending",
          h02Applicable: true,
          verificationState: "unverified",
          bridgeState: "available",
          reasonCode: "OC_GATE_SEMANTICS_UNPROVEN",
        },
      })
    );
    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    const toggle = await screen.findByTestId("native-connection-details-toggle");
    fireEvent.click(toggle);
    const block = await screen.findByTestId("native-macos-admission-evidence");
    expect(block.textContent).toContain("此构建的窗口归属尚未验证");
    expect(block.textContent).toContain("需要 H02 原窗实时确认");
    expect(block.textContent).not.toContain("请重新绑定");
    expect(block.textContent).not.toMatch(/PID\s*\d+/i);
  });

  it("原窗实时确认失败与仅服务桥不可用区分展示，且仅服务桥不可用不整表锁写", async () => {
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        operationDecisions: {
          send: { compatibility: "supported", allowed: true },
        },
        macosAdmissionEvidence: {
          observerState: "failed",
          h02Applicable: true,
          verificationState: "failed",
          bridgeState: "absent",
        },
      })
    );
    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    const input = await screen.findByTestId("native-input");
    fireEvent.change(input, { target: { value: "hello mac" } });
    expect(screen.getByTestId("native-send")).toBeEnabled();

    fireEvent.click(screen.getByTestId("native-connection-details-toggle"));
    const block = await screen.findByTestId("native-macos-admission-evidence");
    expect(block.textContent).toContain("原窗实时确认失败");
    expect(block.textContent).toContain("仅服务桥不可用");
  });

  it("迟到回执不清空用户在途新输入且携带冻结的 capabilityRevision", async () => {
    let resolveSubmit!: (value: { actionId: string; state: "confirmed" }) => void;
    vi.mocked(submitOpenCodeAction).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveSubmit = resolve;
        })
    );
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        capabilityRevision: "cap-v1-frozen",
        operationDecisions: {
          send: { compatibility: "supported", allowed: true },
        },
      })
    );
    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    const input = await screen.findByTestId("native-input");
    fireEvent.change(input, { target: { value: "first" } });
    fireEvent.click(screen.getByTestId("native-send"));

    await waitFor(() => expect(submitOpenCodeAction).toHaveBeenCalledTimes(1));
    const call = vi.mocked(submitOpenCodeAction).mock.calls[0];
    expect(call[4]).toBe("cap-v1-frozen");

    // 发送在途时用户修改草稿
    fireEvent.change(input, { target: { value: "second draft" } });
    resolveSubmit({ actionId: call[0].actionId, state: "confirmed" });

    await waitFor(() => {
      expect((screen.getByTestId("native-input") as HTMLTextAreaElement).value).toBe(
        "second draft"
      );
    });
  });

  it("空队列且 readAgents=false 时会话选项中的暂停/恢复仍可达", async () => {
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        readCapabilities: {
          readAgents: false,
          readActionList: false,
          readOutbox: true,
          verifyAction: false,
          confirmUnknown: false,
          reselect: false,
          reconnectCommand: false,
        },
      })
    );
    vi.mocked(fetchNativeOutbox).mockResolvedValue({
      sessionId: "ses_mac_1",
      revision: 3,
      paused: true,
      items: [],
    });
    vi.mocked(submitOpenCodeAction).mockResolvedValue({
      actionId: "act_resume_1",
      state: "confirmed",
    });

    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    const trigger = await screen.findByTestId("native-session-options-trigger");
    expect(screen.queryByTestId("native-mode-select")).toBeNull();
    fireEvent.click(trigger);
    const resumeBtn = await screen.findByTestId("session-options-outbox-pause");
    expect(resumeBtn).toBeEnabled();
    expect(resumeBtn.textContent).toContain("恢复");
  });

  it("WP-6 physical_v2 渲染统一物理归属诊断块且不显示 H02 未验证构建文案", async () => {
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        attributionTrack: "physical_v2",
        admissionEvidence: {
          version: 1,
          launchForm: "managed",
          serviceTopology: "registered",
          tuiSha256: "a".repeat(64),
          serviceSha256: "b".repeat(64),
          contractSha256: "c".repeat(64),
          bridge: "confirmed",
          ownership: "verified",
          generationReady: false,
          operations: [
            {
              operation: "send",
              contractSupported: true,
              admissionRecorded: false,
              allowed: true,
            },
          ],
        },
        macosAdmissionEvidence: {
          observerState: "unverified",
          h02Applicable: false,
          verificationState: "unverified",
          bridgeState: "absent",
          reasonCode: "OC_GATE_SEMANTICS_UNPROVEN",
        },
        operationDecisions: {
          send: { compatibility: "supported", allowed: true },
        },
      })
    );
    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    const toggle = await screen.findByTestId("native-connection-details-toggle");
    fireEvent.click(toggle);
    const unified = await screen.findByTestId("native-admission-evidence");
    expect(unified.textContent).toContain("物理归属准入证据");
    expect(unified.textContent).toContain("受管启动");
    expect(unified.textContent).toContain("目标会话已通过 v2 核验");
    expect(unified.textContent).toContain("同代队列消费者：未就绪");
    expect(screen.queryByTestId("native-macos-admission-evidence")).toBeNull();
    expect(unified.textContent).not.toContain("此构建的窗口归属尚未验证");
  });

  it("WP-6/B7 Keychain 丢失或不可用时显示提示并提供只读重试读取钥匙串按钮（含 owned=false 场景）", async () => {
    vi.mocked(fetchOpenCodeView).mockResolvedValue(
      baseView({
        route: "legacy",
        routeReasonCode: "OC_BINDING_KEY_UNAVAILABLE",
      })
    );
    vi.mocked(retryOpenCodeBindingKey).mockResolvedValue({ status: "ready" });

    render(<OpenCodeNativePanel sessionId="ses_mac_1" expectedHostId="host_1" />);
    const toggle = await screen.findByTestId("native-connection-details-toggle");
    fireEvent.click(toggle);
    const banner = await screen.findByTestId("native-binding-key-unavailable");
    expect(banner.textContent).toContain("不会静默重建密钥");
    fireEvent.click(screen.getByTestId("native-binding-key-retry"));
    await waitFor(() => expect(retryOpenCodeBindingKey).toHaveBeenCalledTimes(1));
    await waitFor(() =>
      expect(screen.getByTestId("native-binding-key-retry-msg").textContent).toContain(
        "已恢复钥匙串读取"
      )
    );
  });
});
