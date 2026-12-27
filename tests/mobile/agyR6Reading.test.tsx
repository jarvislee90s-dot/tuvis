import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import RemoteSettings from "@/mobile/RemoteSettings";
import SessionDetail from "@/mobile/SessionDetail";
import type { ArchivedSession, SessionMessage } from "@/mobile/api";
import {
  currentRemotePreferences,
  remotePreferencesKey,
  setRemotePreferencesScope,
  updateRemotePreferences,
  REMOTE_PREFERENCES_PENDING_SCOPE,
} from "@/mobile/remote-preferences";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";

const hostId = "reading-host";
const scope = "https://test.invalid|reading-host";
const ts = new Date(2024, 3, 9, 8, 7, 6).getTime();
const legacy = {
  version: 1,
  theme: "light",
  fontScale: 1.25,
  sound: false,
  attachmentEntry: false,
};
const user = "  Read **this**  ";
const answer = "A **reply**\n\n```ts\nlet a = 1;\n```";
function msg(seq: number, kind: string, content: string, time: number | null = ts): SessionMessage {
  return {
    seq,
    role: kind === "user" ? "user" : "assistant",
    kind,
    content,
    ts: time,
    collapsed: false,
  };
}
const sample = [
  msg(0, "user", user),
  msg(1, "assistant", answer),
  msg(2, "thinking", "note"),
  msg(3, "tool-result", "tool"),
  msg(4, "assistant", "undated", null),
  msg(5, "user", "zero", 0),
];
function detail(agentType = "claude", form = "cli") {
  installConfirmedTarget({ hostId, sessions: [["demo", agentType]] });
  const session = {
    id: "demo",
    agentType,
    form,
    projectName: "demo",
    projectPath: "/demo",
    status: "idle",
    pid: 1,
    lastActivityAt: "2026-12-24T00:00:00Z",
    activeSubagentCount: 0,
  } as Session;
  return <SessionDetail session={session} expectedHostId={hostId} onBack={() => {}} />;
}
function archive(agentType = "claude", form: "cli" | "app" = "cli") {
  const session: ArchivedSession = {
    sessionId: "demo",
    agentType,
    form,
    projectName: "demo",
    projectPath: "/demo",
    title: "demo",
    lastStatus: "idle",
    lastSeenAt: "2026-12-24T00:00:00Z",
    archiveVersion: "a",
  };
  return <ArchiveDetail session={session} hostId={hostId} onBack={() => {}} />;
}
function network(messages = sample, extra: Record<string, unknown> = {}, fileError?: string) {
  const files = [
    {
      path: "/outside/report.txt",
      origin: "tool_read",
      lastSeq: 1,
      lastTs: ts,
      modified: false,
      hits: 2,
    },
  ];
  const calls: URL[] = [];
  vi.stubGlobal("fetch", async (input: string) => {
    const url = new URL(input, location.origin);
    calls.push(url);
    const path = url.pathname;
    if (path.endsWith("/session-messages/guarded"))
      return Response.json({ hostId, files, truncated: false, ...extra, messages });
    if (path.endsWith("/session-files/guarded"))
      return Response.json({ hostId, files, truncated: false });
    if (path.endsWith("/file") && fileError)
      return Response.json({ error: fileError }, { status: 403 });
    if (path.endsWith("/file"))
      return Response.json({ content: "preview-only", mime: "text/plain", size: 12 });
    if (path.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
    if (path.endsWith("/session-send-info"))
      return Response.json({ injectable: false, channels: [], visibility: "realtime" });
    if (path.endsWith("/opencode/view"))
      return Response.json({
        hostId,
        sessionId: "demo",
        bindingToken: "b",
        routeVersion: 1,
        revision: 1,
        complete: true,
        capabilities: {},
        messages,
        files: {},
        pending: [],
        inbox: [],
        runtimeState: "ready",
        route: "opencode_native",
        routeReasonCode: null,
        ...extra,
      });
    if (path.endsWith("/codex/thread"))
      return Response.json({
        hostId,
        threadId: "demo",
        revision: 1,
        stale: false,
        availability: "controllable",
        capabilities: {
          send: false,
          state: true,
          command: false,
          permissions: false,
          blockingInput: false,
        },
        runtimeStatus: "idle",
        contentState: "ready",
        pending: [],
        truncated: false,
        ...extra,
      });
    return Response.json({
      hostId,
      available: false,
      questions: [],
      options: [],
      subagents: [],
      items: [],
      actions: [],
    });
  });
  return calls;
}
function row(seq: number, side = "assistant") {
  return screen.getByTestId(`${side}-message-copy-${seq}`);
}
beforeEach(() => {
  localStorage.clear();
  localStorage.setItem(remotePreferencesKey(scope), JSON.stringify(legacy));
  setRemotePreferencesScope(scope);
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
  installConfirmedTarget({ hostId });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  setRemotePreferencesScope(null);
  localStorage.clear();
});

it("agy_r6_t10_01_defaults 通用正文有时间且没有角色，子块、工具和无源时间不补时", async () => {
  network();
  render(detail());
  await screen.findByTestId("msg-5");
  expect(document.querySelectorAll("time")).toHaveLength(2);
  for (const element of [row(0, "user"), row(1)]) {
    expect(element.querySelector("time")).toHaveAttribute("datetime", new Date(ts).toISOString());
    expect(element.querySelector("time")).toHaveAttribute(
      "aria-label",
      expect.stringContaining("2024-04-09 08:07:06")
    );
    expect(element.querySelector("time")?.textContent).toContain("08:07");
    expect(within(element).queryByTestId("message-role")).toBeNull();
  }
  expect(screen.getByTestId("copy-block").querySelector("time")).toBeNull();
  expect(row(4).querySelector("time")).toBeNull();
  expect(row(5, "user").querySelector("time")).toBeNull();
});

it.each(["cli", "app"] as const)(
  "agy_r6_t10_01_defaults AG %s 历史保留纯文本并移除旧标题",
  async (form) => {
    network(sample, {
      antigravity: {
        sessionId: "demo",
        form,
        archiveVersion: "a",
        reason: "recorded",
        capabilities: { read: true },
      },
    });
    render(archive("antigravity", form));
    expect((await screen.findByTestId("msg-1")).querySelector("small")).toBeNull();
    expect(screen.getByTestId("msg-1").querySelector(".md-body")).toBeNull();
    expect(row(1).querySelectorAll("time")).toHaveLength(1);
    expect(row(0, "user").querySelectorAll("time")).toHaveLength(1);
    expect(document.querySelectorAll("time")).toHaveLength(2);
    const writeText = vi.fn(async () => {});
    const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      for (const [el, text] of [
        [row(0, "user"), user],
        [row(1), answer],
      ] as const) {
        fireEvent.click(within(el).getByTestId("copy-button"));
        await waitFor(() => expect(writeText).toHaveBeenLastCalledWith(text));
      }
    } finally {
      if (previous) Object.defineProperty(navigator, "clipboard", previous);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  }
);

it("agy_r6_t10_02_copy_height 复制和时间同排，复制仅带各自正文", async () => {
  network();
  const writeText = vi.fn(async () => {});
  const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  try {
    render(archive());
    await screen.findByTestId("msg-1");
    act(() => void updateRemotePreferences({ showMessageRole: true }));
    for (const [element, text] of [
      [row(0, "user"), user],
      [row(1), answer],
      [screen.getByTestId("copy-block"), "let a = 1;\n"],
    ] as const) {
      fireEvent.click(within(element).getByTestId("copy-button"));
      await waitFor(() => expect(writeText).toHaveBeenLastCalledWith(text));
    }
    for (const element of [row(0, "user"), row(1)]) {
      expect(element.querySelectorAll("time")).toHaveLength(1);
      expect(within(element).getByTestId("message-role")).toBeVisible();
      expect(element.closest('[class*="--user-bubble-bg"]')).toBeNull();
    }
    act(() => void updateRemotePreferences({ messageTime: "off" }));
    expect(document.querySelectorAll("time")).toHaveLength(0);
    expect(within(row(1)).getByTestId("copy-check")).toBeVisible();
  } finally {
    if (previous) Object.defineProperty(navigator, "clipboard", previous);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});

it("agy_r6_t10_03_scope 设置立即生效，单字段回退，存储失败与未确认主机不串域", () => {
  const defaults = { messageTime: "both", messageTimeRange: "each", showMessageRole: false };
  expect(currentRemotePreferences()).toMatchObject({
    ...defaults,
    sound: false,
    attachmentEntry: false,
  });
  render(<RemoteSettings onBack={() => {}} />);
  for (const mode of ["off", "user", "assistant", "both"]) {
    fireEvent.click(screen.getByTestId("message-time-" + mode));
    expect(currentRemotePreferences().messageTime).toBe(mode);
  }
  fireEvent.click(screen.getByTestId("message-range-lastPerRole"));
  fireEvent.click(screen.getByTestId("message-role-toggle"));
  expect(JSON.parse(localStorage.getItem(remotePreferencesKey(scope))!)).toMatchObject({
    ...legacy,
    messageTime: "both",
    messageTimeRange: "lastPerRole",
    showMessageRole: true,
  });
  const other = scope + "-other";
  localStorage.setItem(
    remotePreferencesKey(other),
    JSON.stringify({
      ...legacy,
      messageTime: "bad",
      messageTimeRange: "lastPerRole",
      showMessageRole: 1,
    })
  );
  act(() => setRemotePreferencesScope(other));
  expect(currentRemotePreferences()).toMatchObject({
    ...defaults,
    messageTimeRange: "lastPerRole",
  });
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw Error("quota");
  });
  fireEvent.click(screen.getByTestId("message-time-off"));
  expect(currentRemotePreferences().messageTime).toBe("off");
  act(() => setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE));
  expect(currentRemotePreferences()).toMatchObject(defaults);
  fireEvent.click(screen.getByTestId("message-role-toggle"));
  expect(currentRemotePreferences().showMessageRole).toBe(true);
  expect(localStorage.getItem(remotePreferencesKey())).toBeNull();
  act(() => setRemotePreferencesScope(scope));
  expect(currentRemotePreferences()).toMatchObject({
    messageTime: "both",
    messageTimeRange: "lastPerRole",
    showMessageRole: true,
  });
});

it("agy_r6_t10_03_scope 向前分页重编号保留末条，缺时不前移，排除过程与空占位", async () => {
  const page = [
    msg(0, "user", "old"),
    msg(1, "assistant", "real"),
    msg(2, "user", "last", null),
    msg(3, "assistant", ""),
    msg(4, "thinking", "trace"),
    msg(5, "tool-result", "result"),
    msg(6, "system-note", "system"),
  ];
  network(page, { truncated: true });
  updateRemotePreferences({ messageTimeRange: "lastPerRole" });
  render(archive());
  await screen.findByTestId("msg-6");
  expect(document.querySelectorAll("time")).toHaveLength(1);
  expect(row(1).querySelector("time")).toBeVisible();
  network([
    msg(0, "assistant", "earlier", ts + 12345),
    ...page.map((m) => ({ ...m, seq: m.seq + 1 })),
  ]);
  fireEvent.click(screen.getByTestId("load-more"));
  await screen.findByTestId("msg-7");
  expect(document.querySelectorAll("time")).toHaveLength(1);
  expect(row(2).querySelector("time")).toBeVisible();
  for (const [mode, count] of [
    ["off", 0],
    ["user", 1],
    ["assistant", 2],
    ["both", 3],
  ] as const) {
    act(() => void updateRemotePreferences({ messageTime: mode, messageTimeRange: "each" }));
    expect(document.querySelectorAll("time")).toHaveLength(count);
  }
});

it.each([true, false])(
  "agy_r6_t10_03_scope OpenCode 原生同记录分块只出一个操作行，完整尾部 %s",
  async (complete) => {
    network(
      [
        msg(0, "user", "q"),
        msg(1, "assistant", "one"),
        msg(2, "thinking", "process"),
        msg(3, "assistant", "two"),
      ],
      { complete, messageIds: { "0": "u", "1": "a", "2": "a", "3": "a" } }
    );
    render(<OpenCodeNativePanel sessionId="demo" expectedHostId={hostId} />);
    fireEvent.click(await screen.findByTestId("native-messages-toggle"));
    await screen.findByTestId("native-msg-3");
    expect(screen.getByTestId("native-msg-0").querySelectorAll("time")).toHaveLength(1);
    expect(screen.getByTestId("native-msg-3").querySelectorAll("time")).toHaveLength(1);
    expect(
      screen.getByTestId("native-msg-1").querySelector("[data-testid=copy-button]")
    ).toBeNull();
    expect(screen.getByTestId("native-msg-body-3").querySelector("time")).toBeNull();
    act(() => void updateRemotePreferences({ messageTimeRange: "lastPerRole" }));
    expect(document.querySelectorAll("time")).toHaveLength(complete ? 2 : 0);
  }
);

it("agy_r6_t10_03_scope Codex 同一 ID 流式更新只保留一行，partial 不冒充尾部", async () => {
  const messages = [
    { id: "u", role: "user", kind: "userMessage", text: "q", ts },
    { id: "a", role: "assistant", kind: "agentMessage", text: "new", ts },
    { id: "p", role: "assistant", kind: "thinking", text: "process", ts },
  ];
  network([], { messages });
  updateRemotePreferences({ messageTimeRange: "lastPerRole" });
  render(detail("codex", "app"));
  const es = await waitFor(() => MockEventSource.latest());
  const emit = (revision: number, contentState: string) =>
    act(() =>
      es.emit("snapshot", {
        hostId,
        threadId: "demo",
        revision,
        stale: false,
        availability: "controllable",
        capabilities: {
          send: false,
          state: true,
          command: false,
          permissions: false,
          blockingInput: false,
        },
        runtimeStatus: "idle",
        contentState,
        pending: [],
        truncated: false,
        messages: messages.map((m) =>
          revision > 1 && m.id === "a" ? { ...m, text: "updated" } : m
        ),
      })
    );
  emit(1, "ready");
  await screen.findByTestId("codex-assistant-copy-a");
  expect(screen.getByTestId("codex-user-copy-u").querySelector("time")).toBeVisible();
  emit(2, "ready");
  await screen.findByText("updated");
  expect(screen.getByTestId("codex-msg-a").querySelectorAll("time")).toHaveLength(1);
  expect(document.querySelectorAll("time")).toHaveLength(2);
  emit(3, "partial");
  expect(document.querySelectorAll("time")).toHaveLength(0);
});

it.each(["claude", "antigravity"])(
  "agy_r6_t10_04_files %s 活动文件仍经共用入口，归档只读不升级授权",
  async (agentType) => {
    const calls = network(
      [
        msg(1, "assistant", "/outside/report.txt /outside/report.txt"),
        msg(2, "system-note", "/outside/forged.txt"),
      ],
      {
        antigravity: {
          sessionId: "demo",
          form: "cli",
          archiveVersion: "a",
          reason: "recorded",
          capabilities: { read: true },
        },
      }
    );
    const view = render(detail(agentType));
    await screen.findByTestId("msg-1");
    fireEvent.click(await screen.findByTestId("file-panel-button"));
    expect(await screen.findByTestId("file-row-0-open")).toHaveTextContent("report.txt");
    expect(screen.queryByTestId("file-row-1-open")).toBeNull();
    expect(screen.queryByText("forged.txt")).toBeNull();
    fireEvent.change(await screen.findByTestId("file-search-input"), {
      target: { value: "report" },
    });
    fireEvent.click(screen.getByTestId("file-search-run"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("preview-code")).toHaveTextContent("preview-only");
    expect(
      calls
        .filter((url) => url.pathname.endsWith("/file"))
        .map((url) => url.searchParams.get("path"))
    ).toEqual(["/outside/report.txt"]);
    view.unmount();
    const historyStart = calls.length;
    render(archive(agentType));
    await screen.findByTestId("msg-1");
    expect(screen.queryByTestId("file-panel-button")).toBeNull();
    expect(screen.queryByTestId("file-link")).toBeNull();
    expect(calls.slice(historyStart).map((url) => url.pathname)).toEqual([
      expect.stringMatching(/\/session-messages\/guarded$/),
    ]);
  }
);

it("agy_r6_t10_03_scope 设置页实时预览使用同一时间和名称策略", () => {
  render(<RemoteSettings onBack={() => {}} />);
  const preview = screen.getByTestId("remote-settings-preview");
  expect(preview.querySelectorAll("time")).toHaveLength(2);
  fireEvent.click(screen.getByTestId("message-time-user"));
  expect(preview.querySelectorAll("time")).toHaveLength(1);
  expect(preview.querySelector('[data-message-actions="user"] time')).toBeVisible();
  fireEvent.click(screen.getByTestId("message-role-toggle"));
  expect(within(preview).getAllByTestId("message-role")).toHaveLength(2);
  fireEvent.click(screen.getByTestId("message-time-off"));
  expect(preview.querySelector("time")).toBeNull();
});

it("agy_r6_t10_03_scope 写入失败的本页阅读偏好不冻结后续字号与外观编辑", () => {
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw Error("quota");
  });
  updateRemotePreferences({ messageTime: "off" });
  updateRemotePreferences({ textSize: "large", theme: "light" });
  expect(currentRemotePreferences()).toMatchObject({
    messageTime: "off",
    textSize: "large",
    theme: "light",
  });
});

it("agy_r6_t10_01_defaults 按本地日历缩短日期，越界和非正值省略", async () => {
  vi.setSystemTime(new Date(2025, 3, 10, 12, 0));
  try {
    network([
      msg(0, "user", "a", new Date(2025, 3, 10, 5, 3).getTime()),
      msg(1, "assistant", "b", new Date(2025, 3, 9, 9, 8).getTime()),
      msg(2, "assistant", "c", ts),
      msg(3, "user", "d", -1),
      msg(4, "assistant", "e", Number.MAX_SAFE_INTEGER),
    ]);
    render(archive());
    await screen.findByTestId("msg-4");
    expect(Array.from(document.querySelectorAll("time"), (el) => el.textContent)).toEqual([
      "05:03",
      "04-09 09:08",
      "2024-04-09 08:07",
    ]);
  } finally {
    vi.useRealTimers();
  }
});

it.each(["not_found", "not_file"])(
  "agy_r6_t10_04_files 文件 %s 时不把拒绝响应冒充预览",
  async (reason) => {
    network([msg(1, "assistant", "/outside/report.txt")], {}, reason);
    render(detail());
    await screen.findByTestId("msg-1");
    fireEvent.click(await screen.findByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("preview-error")).toBeVisible();
    expect(screen.queryByTestId("preview-code")).toBeNull();
  }
);

it("agy_r6_t10_02_copy_height OpenCode 合并同一原生记录时保留正文间的空白块，排除工具输出", async () => {
  network(
    [
      msg(0, "assistant", "one"),
      msg(1, "assistant", "\n\n"),
      msg(2, "tool-result", "skip"),
      msg(3, "assistant", "two"),
    ],
    { messageIds: { "0": "a", "1": "a", "2": "a", "3": "a" } }
  );
  const writeText = vi.fn(async () => {});
  const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  try {
    render(<OpenCodeNativePanel sessionId="demo" expectedHostId={hostId} />);
    fireEvent.click(await screen.findByTestId("native-messages-toggle"));
    fireEvent.click(
      within(await screen.findByTestId("assistant-message-copy-3")).getByTestId("copy-button")
    );
    await waitFor(() => expect(writeText).toHaveBeenCalledExactlyOnceWith("one\n\ntwo"));
  } finally {
    if (previous) Object.defineProperty(navigator, "clipboard", previous);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});

// 浏览器没有桌面事件桥。撤销 setup 的全局桌面替身，让错误订阅直接暴露。
vi.unmock("@tauri-apps/api/event");
vi.unmock("@tauri-apps/api/core");

it("agy_r6_t10_03_scope 浏览器无桌面桥时仍能打开普通会话", async () => {
  network();
  render(detail("zcode"));
  expect(await screen.findByTestId("msg-0")).toBeVisible();
});

it.each([true, false])(
  "agy_r6_t10_03_scope OpenCode 纯附件末条实物有无 %s，不为其伪造正文复制",
  async (hasFile) => {
    network([msg(0, "user", "OK"), msg(1, "assistant", "yes"), msg(2, "user", "", null)], {
      files: hasFile ? { "2": [{ name: "demo.txt", mime: "text/plain" }] } : {},
      messageIds: { "0": "u", "1": "a", "2": "attachment" },
    });
    updateRemotePreferences({ messageTimeRange: "lastPerRole" });
    render(<OpenCodeNativePanel sessionId="demo" expectedHostId={hostId} />);
    fireEvent.click(await screen.findByTestId("native-messages-toggle"));
    const last = await screen.findByTestId("native-msg-2");
    expect(within(last).queryByTestId("copy-button")).toBeNull();
    expect(within(last).queryAllByTestId("native-file")).toHaveLength(hasFile ? 1 : 0);
    expect(row(1).querySelector("time")).toBeVisible();
    expect(row(0, "user").querySelectorAll("time")).toHaveLength(hasFile ? 0 : 1);
  }
);

it.each([true, false])(
  "agy_r6_t10_03_scope DSH 纯附件末条实物有无 %s，不把时间移给更早的用户消息",
  async (hasMedia) => {
    const latest = msg(2, "user", "", null);
    if (hasMedia) {
      latest.media = [{ refId: "r1", kind: "image", name: "photo.png", unavailable: true }];
      latest.blocks = [{ kind: "media", refId: "r1" }];
    }
    network([msg(0, "user", "OK"), msg(1, "assistant", "yes"), latest]);
    updateRemotePreferences({ messageTimeRange: "lastPerRole" });
    render(detail("dsh"));
    const last = await screen.findByTestId("msg-2");
    expect(within(last).queryByTestId("copy-button")).toBeNull();
    expect(row(1).querySelector("time")).toBeVisible();
    expect(row(0, "user").querySelectorAll("time")).toHaveLength(hasMedia ? 0 : 1);
  }
);

it.each(["image", "omitted", "placeholder"])(
  "agy_r6_t10_03_scope Codex 纯附件末条 %s 不制造空复制行",
  async (kind) => {
    const messages = [
      { id: "u", role: "user", kind: "userMessage", text: "OK", ts },
      { id: "a", role: "assistant", kind: "agentMessage", text: "yes", ts },
      {
        id: "file",
        role: "user",
        kind: "userMessage",
        text: "",
        ts: null,
        artifacts:
          kind === "image"
            ? [
                {
                  artifactId: "photo",
                  kind: "image",
                  source: "local_image",
                  path: "/demo/photo.png",
                  ordinal: 0,
                },
              ]
            : [],
        omittedArtifactCount: kind === "omitted" ? 1 : 0,
        turnImageCount: 1,
      },
    ];
    network();
    updateRemotePreferences({ messageTimeRange: "lastPerRole" });
    render(detail("codex", "app"));
    const es = await waitFor(() => MockEventSource.latest());
    act(() =>
      es.emit("snapshot", {
        hostId,
        threadId: "demo",
        revision: 1,
        stale: false,
        availability: "controllable",
        capabilities: {
          send: false,
          state: true,
          command: false,
          permissions: false,
          blockingInput: false,
        },
        runtimeStatus: "idle",
        contentState: "ready",
        pending: [],
        truncated: false,
        messages,
      })
    );
    const last = await screen.findByTestId("codex-msg-file");
    expect(within(last).queryByTestId("copy-button")).toBeNull();
    expect(screen.getByTestId("codex-assistant-copy-a").querySelector("time")).toBeVisible();
    expect(screen.getByTestId("codex-user-copy-u").querySelectorAll("time")).toHaveLength(
      kind === "placeholder" ? 1 : 0
    );
  }
);

it("agy_r6_t10_02_copy_height 复制失败仍提示手动复制，时间和按键保持可用", async () => {
  network();
  render(archive());
  await screen.findByTestId("msg-0");
  for (const element of [row(0, "user"), row(1)]) {
    const button = within(element).getByTestId("copy-button");
    fireEvent.click(button);
    expect(await within(element).findByRole("alert")).toHaveTextContent(/Copy failed|复制失败/);
    expect(button).toBeEnabled();
    expect(element.querySelector("time")).toBeVisible();
  }
});

it.each(["cli", "app"] as const)(
  "agy_r6_t10_01_defaults AG 活动 %s 共用复制与时间，分页不重复",
  async (form) => {
    const meta = {
      sessionId: "demo",
      form,
      reason: "recorded",
      pending: false,
      capabilities: { read: true },
    };
    const replyTs = ts + 61023;
    const records = [
      msg(0, "user", user),
      msg(1, "assistant", answer, replyTs),
      msg(2, "assistant", "missing", null),
      msg(3, "thinking", "trace"),
    ];
    network(records, { antigravity: meta, truncated: true });
    const writeText = vi.fn(async () => {});
    const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      render(detail("antigravity", form));
      const first = await screen.findByTestId("msg-0");
      const area = screen.getByTestId("message-area");
      expect(area.querySelectorAll("time")).toHaveLength(2);
      expect(area.querySelector("article small")).toBeNull();
      expect(within(area).queryByTestId("message-role")).toBeNull();
      expect(area.querySelectorAll("[data-message-actions]")).toHaveLength(3);
      expect(screen.getByTestId("msg-3").querySelector("time")).toBeNull();
      expect(row(0, "user").closest('[class*="--user-bubble-bg"]')).toBeNull();
      expect(row(2).querySelector("time")).toBeNull();
      for (const [el, text, source, full] of [
        [row(0, "user"), user, ts, "2024-04-09 08:07:06"],
        [row(1), answer, replyTs, "2024-04-09 08:08:07"],
      ] as const) {
        const time = el.querySelector("time");
        expect(time).toHaveAttribute("datetime", new Date(source).toISOString());
        expect(time?.textContent).toBe(full.slice(0, -3));
        expect(time).toHaveAccessibleName(expect.stringContaining(full));
        expect(time).toHaveAttribute("title", expect.stringContaining(full));
        fireEvent.click(within(el).getByTestId("copy-button"));
        await waitFor(() => expect(writeText).toHaveBeenLastCalledWith(text));
      }
      if (form === "app") expect(document.querySelector("textarea")).toBeNull();
      act(
        () =>
          void updateRemotePreferences({
            messageTimeRange: "lastPerRole",
            showMessageRole: true,
            textSize: "large",
          })
      );
      expect(area).toHaveAttribute("data-font-scale", "1.25");
      expect(area.querySelectorAll("time")).toHaveLength(1);
      expect(within(area).getAllByTestId("message-role")).toHaveLength(3);
      network([msg(0, "user", "earlier"), ...records.map((m) => ({ ...m, seq: m.seq + 1 }))], {
        antigravity: meta,
      });
      fireEvent.click(screen.getByTestId("load-more"));
      await screen.findByTestId("msg-4");
      expect(screen.getByTestId("msg-1")).toBe(first);
      expect(area.querySelectorAll("time")).toHaveLength(1);
      expect(row(1, "user").querySelector("time")).toBeVisible();
      expect(area.querySelectorAll("[data-message-actions]")).toHaveLength(4);
    } finally {
      if (previous) Object.defineProperty(navigator, "clipboard", previous);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  }
);
