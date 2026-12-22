// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { act, render, screen, fireEvent, waitFor, cleanup } from "@testing-library/react";
import { currentPairingEpoch } from "../../src/mobile/pairing-epoch";
import i18n from "../../src/i18n";
import { validGroup } from "../../src/mobile/antigravity/answers";
import { PendingCard } from "../../src/mobile/antigravity/PendingCard";
import { ModePicker } from "../../src/mobile/antigravity/ModePicker";
import { clearPendingDrafts } from "../../src/mobile/antigravity/pendingDrafts";
import type { Answer, ControlView, Pending, Question } from "../../src/mobile/antigravity/api";
import fixtureCases from "../fixtures/antigravity_t24_questions.json";

const baseTarget = {
  hostId: "host-1",
  sessionId: "agy:cli:100:17:root",
  form: "cli" as const,
  binding: "d-ticket.sig",
  viewId: "view-1",
  turn: "t1",
};

function mockFetchJson(body: object, status = 200) {
  return vi.fn(async (_url: string, init: { body: string }) =>
    Response.json({ ...body, actionId: JSON.parse(init.body).actionId }, { status })
  );
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  sessionStorage.clear();
  localStorage.clear();
  clearPendingDrafts();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("agy_p4_t23 approval card", () => {
  it("renders only allowed choices without permanent approval buttons and submits once", async () => {
    const fetchMock = mockFetchJson({
      hostId: "host-1",
      sessionId: "agy:cli:100:17:root",
      state: "applied",
    });
    vi.stubGlobal("fetch", fetchMock);

    const pending: Pending = {
      id: "req-A",
      revision: "r1",
      turn: "t1",
      type: "permission",
      choices: ["approve", "reject", "always_allow"],
      summary: "Write temp/demo.txt",
      questions: [],
    };
    const view: ControlView = {
      ...baseTarget,
      phase: "blocked",
      allowed: ["approve"],
      pending,
    };
    const refresh = vi.fn();
    const expire = vi.fn();

    render(
      <PendingCard
        view={view}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={expire}
        refresh={refresh}
      />
    );

    expect(screen.getByRole("button", { name: /Allow once/i })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Reject/i })).toBeNull();
    expect(screen.queryByText(/always/i)).toBeNull();
    expect(screen.queryByText(/permanent/i)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /Allow once/i }));

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(1);
    });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/m/api/v1/antigravity/actions");
    const payload = JSON.parse(init.body);
    expect(payload.kind).toBe("approve");
    expect(payload.turn).toBe("t1");
    expect(payload.id).toBe("req-A");
    expect(payload.revision).toBe("r1");
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("rejects on its own without approve permission", async () => {
    const fetchMock = mockFetchJson({
      hostId: "host-1",
      sessionId: "agy:cli:100:17:root",
      state: "applied",
    });
    vi.stubGlobal("fetch", fetchMock);

    const pending: Pending = {
      id: "req-B",
      revision: "r2",
      turn: "t2",
      type: "permission",
      choices: ["approve", "reject"],
      summary: "Run shell command",
      questions: [],
    };
    const view: ControlView = {
      ...baseTarget,
      turn: "t2",
      phase: "blocked",
      allowed: ["reject"],
      pending,
    };

    render(
      <PendingCard
        view={view}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );

    expect(screen.queryByRole("button", { name: /Allow once/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Reject/i }));

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(1);
    });
    const payload = JSON.parse(fetchMock.mock.calls[0][1].body);
    expect(payload.kind).toBe("reject");
    expect(payload.id).toBe("req-B");
    expect(payload.revision).toBe("r2");
  });

  it("disables stale buttons when pending revision changes", () => {
    const pendingV1: Pending = {
      id: "req-A",
      revision: "r1",
      turn: "t1",
      type: "permission",
      choices: ["approve", "reject"],
      summary: "Action v1",
      questions: [],
    };
    const pendingV2: Pending = { ...pendingV1, revision: "r2", summary: "Action v2" };
    const { rerender } = render(
      <PendingCard
        view={{
          ...baseTarget,
          phase: "blocked",
          allowed: ["approve", "reject"],
          pending: pendingV1,
        }}
        pending={pendingV1}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );
    expect(screen.getByText("Action v1")).toBeTruthy();

    rerender(
      <PendingCard
        view={{ ...baseTarget, phase: "blocked", allowed: [], pending: pendingV2 }}
        pending={pendingV2}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );
    expect(screen.queryByText("Action v1")).toBeNull();
    expect(screen.getByText("Action v2")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Allow once/i })).toBeNull();
  });
});

describe("agy_p4_t24 question card", () => {
  it("agy_p4_t24 refuses stale choices and double answers", () => {
    const q: Question = {
      id: "q",
      label: "Pick",
      values: ["a", "b"],
      multiple: false,
      required: true,
      allowText: true,
    };
    const a: Answer = { questionId: "q", values: ["a"] };
    expect(validGroup([q], [a])).toBe(true);
    expect(validGroup([q], [{ ...a, values: ["c"] }])).toBe(false);
    expect(validGroup([q], [{ ...a, freeText: "b" }])).toBe(false);
    expect(validGroup([q], [{ ...a, values: [], skip: true }])).toBe(false);
  });

  it("matches shared JSON fixture cases", () => {
    for (const c of fixtureCases) {
      expect(validGroup(c.questions as Question[], c.answers as Answer[]), c.name).toBe(c.expected);
    }
  });

  it("keeps drafts local with zero POST while paging/editing/clearing and submits once", async () => {
    const fetchMock = mockFetchJson({
      hostId: "host-1",
      sessionId: "agy:cli:100:17:root",
      state: "applied",
    });
    vi.stubGlobal("fetch", fetchMock);

    const pending: Pending = {
      id: "qset-1",
      revision: "rev-1",
      turn: "t1",
      type: "questions",
      choices: [],
      summary: "Answer questions",
      questions: [
        {
          id: "q1",
          label: "First question",
          values: ["a", "b"],
          multiple: false,
          required: true,
          allowText: true,
        },
        {
          id: "q2",
          label: "Second question",
          values: ["x", "y"],
          multiple: true,
          required: false,
          allowText: false,
          allowSkip: true,
        },
      ],
    };
    const view: ControlView = {
      ...baseTarget,
      phase: "blocked",
      allowed: ["answer"],
      pending,
    };

    const { rerender } = render(
      <PendingCard
        view={view}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );

    fireEvent.click(screen.getByLabelText("a"));
    fireEvent.click(screen.getByRole("button", { name: /Next/i }));
    fireEvent.click(screen.getByRole("checkbox", { name: /Skip/i }));
    expect(fetchMock).not.toHaveBeenCalled();

    // Back and edit to free text, clear, then select again — still zero POST
    fireEvent.click(screen.getByRole("button", { name: /Previous/i }));
    const textInput = screen.getByRole("textbox");
    fireEvent.change(textInput, { target: { value: "secret-local-draft" } });
    expect(fetchMock).not.toHaveBeenCalled();
    expect(sessionStorage.length).toBe(0);
    expect(localStorage.length).toBe(0);

    fireEvent.click(screen.getByRole("button", { name: /Clear/i }));
    fireEvent.click(screen.getByLabelText("b"));
    expect(fetchMock).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: /Submit answers/i }));
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    const payload = JSON.parse(fetchMock.mock.calls[0][1].body);
    expect(payload.kind).toBe("answer");
    expect(payload.answers).toEqual([
      { questionId: "q1", values: ["b"] },
      { questionId: "q2", values: [], skip: true },
    ]);

    // Switching revision isolates drafts
    const pendingV2: Pending = { ...pending, revision: "rev-2" };
    rerender(
      <PendingCard
        view={{ ...view, pending: pendingV2 }}
        pending={pendingV2}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );
    expect((screen.getByLabelText("b") as HTMLInputElement).checked).toBe(false);
  });
});

describe("agy_p4_t25 mode picker", () => {
  it("shows readonly badge without fake toggle button when mode is not allowed", () => {
    const view: ControlView = {
      ...baseTarget,
      phase: "idle",
      allowed: [],
      currentMode: "plan",
      modes: ["normal", "plan"],
      modeRevision: "m1",
    };
    render(
      <ModePicker view={view} epoch={currentPairingEpoch()} expire={vi.fn()} refresh={vi.fn()} />
    );
    expect(screen.getByText(/plan/i)).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("submits mode change for CLI when idle and allowed", async () => {
    const fetchMock = mockFetchJson({
      hostId: "host-1",
      sessionId: "agy:cli:100:17:root",
      state: "applied",
    });
    vi.stubGlobal("fetch", fetchMock);

    const view: ControlView = {
      ...baseTarget,
      phase: "idle",
      allowed: ["mode"],
      currentMode: "normal",
      modes: ["normal", "plan"],
      modeRevision: "m1",
    };
    const refresh = vi.fn();
    render(
      <ModePicker view={view} epoch={currentPairingEpoch()} expire={vi.fn()} refresh={refresh} />
    );
    const select = screen.getByRole("combobox");
    fireEvent.change(select, { target: { value: "plan" } });
    fireEvent.click(screen.getByRole("button", { name: /Switch mode/i }));

    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    const payload = JSON.parse(fetchMock.mock.calls[0][1].body);
    expect(payload.kind).toBe("mode");
    expect(payload.revision).toBe("m1");
    expect(payload.value).toBe("plan");
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("never renders mode picker for App form", () => {
    const view: ControlView = {
      ...baseTarget,
      form: "app",
      phase: "idle",
      allowed: ["mode"],
      currentMode: "normal",
      modes: ["normal", "plan"],
      modeRevision: "m1",
    };
    const { container } = render(
      <ModePicker view={view} epoch={currentPairingEpoch()} expire={vi.fn()} refresh={vi.fn()} />
    );
    expect(container.firstChild).toBeNull();
  });
});

describe("agy_p4_t26 plan card", () => {
  it("allows accept without feedback and return with non-empty feedback when full content is present", async () => {
    const fetchMock = mockFetchJson({
      hostId: "host-1",
      sessionId: "agy:cli:100:17:root",
      state: "applied",
    });
    vi.stubGlobal("fetch", fetchMock);

    const pending: Pending = {
      id: "plan-1",
      revision: "v1",
      turn: "t1",
      type: "plan",
      choices: ["acceptPlan", "returnPlan"],
      summary: "Refactor parser",
      questions: [],
      planFullContent: true,
      planText: "Step 1: Keep tests.\nStep 2: Apply minimal fix.",
    };
    const view: ControlView = {
      ...baseTarget,
      phase: "blocked",
      allowed: ["acceptPlan", "returnPlan"],
      pending,
    };

    render(
      <PendingCard
        view={view}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );

    expect(screen.getByText(/Step 1: Keep tests/)).toBeTruthy();
    const returnBtn = screen.getByRole("button", {
      name: /Return with feedback/i,
    }) as HTMLButtonElement;
    expect(returnBtn.disabled).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: /Approve plan/i }));
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    const payload = JSON.parse(fetchMock.mock.calls[0][1].body);
    expect(payload.kind).toBe("acceptPlan");
    expect(payload.feedback).toBeUndefined();
  });

  it.each([false, undefined])(
    "hides approve and return buttons without full plan proof %s",
    (proof) => {
      const pending: Pending = {
        id: "plan-2",
        revision: "v1",
        turn: "t1",
        type: "plan",
        choices: ["acceptPlan", "returnPlan"],
        summary: "Truncated plan",
        questions: [],
        planFullContent: proof,
        planText: "Partial...",
      };
      render(
        <PendingCard
          view={{ ...baseTarget, phase: "blocked", allowed: ["acceptPlan", "returnPlan"], pending }}
          pending={pending}
          epoch={currentPairingEpoch()}
          expire={vi.fn()}
          refresh={vi.fn()}
        />
      );
      expect(screen.queryByRole("button", { name: /Approve plan/i })).toBeNull();
      expect(screen.queryByRole("button", { name: /Return with feedback/i })).toBeNull();
      expect(screen.getByText(/full plan/i)).toBeTruthy();
    }
  );

  it("preserves question draft and unknown check state across unmount/remount refresh with new binding", async () => {
    const fetchMock = vi.fn().mockRejectedValueOnce(new Error("network drop"));
    vi.stubGlobal("fetch", fetchMock);

    const pending: Pending = {
      id: "plan-refresh",
      revision: "v1",
      turn: "t1",
      type: "plan",
      choices: ["acceptPlan", "returnPlan"],
      summary: "Plan survive refresh",
      questions: [],
      planFullContent: true,
      planText: "Full plan body",
    };
    const view1: ControlView = {
      ...baseTarget,
      binding: "d-ticket-1.sig",
      phase: "blocked",
      allowed: ["acceptPlan", "returnPlan"],
      pending,
    };

    const { unmount } = render(
      <PendingCard
        view={view1}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "keep tests intact" } });
    fireEvent.click(screen.getByRole("button", { name: /Return with feedback/i }));
    await waitFor(() => expect(screen.getByRole("button", { name: /Check result/i })).toBeTruthy());
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // 模拟 10 秒正文刷新导致 control 短暂 undefined → PendingCard 卸载，随后以新 binding 重挂
    unmount();
    render(
      <PendingCard
        view={{ ...view1, binding: "d-ticket-2.sig" }}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );

    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("keep tests intact");
    expect(screen.getByRole("button", { name: /Check result/i })).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // 撤权清理后草稿与待核对状态被清空
    clearPendingDrafts();
  });
});

it.each(["permission", "mode"])(
  "agy_p4_t23 wrong action receipt cannot refresh %s",
  async (kind) => {
    const refresh = vi.fn();
    const fetch = vi.fn(async () =>
      Response.json({ ...baseTarget, actionId: "foreign", state: "applied" })
    );
    vi.stubGlobal("fetch", fetch);
    const props = { epoch: currentPairingEpoch(), expire: vi.fn(), refresh };
    if (kind === "mode") {
      render(
        <ModePicker
          {...props}
          view={{
            ...baseTarget,
            phase: "idle",
            allowed: ["mode"],
            currentMode: "normal",
            modes: ["normal", "plan"],
            modeRevision: "m1",
          }}
        />
      );
      fireEvent.change(screen.getByRole("combobox"), { target: { value: "plan" } });
      fireEvent.click(screen.getByText(/Switch mode/i));
    } else {
      const pending: Pending = {
        id: "req",
        type: "permission",
        turn: "t1",
        revision: "r1",
        choices: ["approve"],
        questions: [],
        summary: "test",
      };
      render(
        <PendingCard
          {...props}
          pending={pending}
          view={{ ...baseTarget, phase: "blocked", allowed: ["approve"], pending }}
        />
      );
      fireEvent.click(screen.getByRole("button"));
    }
    expect(await screen.findByRole("button", { name: /Check result/i })).toBeTruthy();
    expect(refresh).not.toHaveBeenCalled();
    expect(fetch).toHaveBeenCalledTimes(1);
  }
);

it("agy_p4_t26 isolates drafts by pairing, host, session, view, turn, object and revision", () => {
  const pending: Pending = {
    id: "plan-isolated",
    revision: "revision",
    turn: "t1",
    type: "plan",
    summary: "Plan",
    questions: [],
    choices: ["returnPlan"],
    planFullContent: true,
    planText: "Full plan",
  };
  const original: ControlView = {
    ...baseTarget,
    phase: "blocked",
    allowed: ["returnPlan"],
    pending,
  };
  function card(view: ControlView, epoch = currentPairingEpoch()) {
    return (
      <PendingCard
        view={view}
        pending={view.pending!}
        epoch={epoch}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );
  }
  const { rerender } = render(card(original));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "local draft" } });
  rerender(card({ ...original, binding: "renewed" }));
  expect(screen.getByRole("textbox")).toHaveValue("local draft");
  for (const changed of [
    { hostId: "other" },
    { sessionId: "other" },
    { viewId: "other" },
    { turn: "t2", pending: { ...pending, turn: "t2" } },
    { pending: { ...pending, id: "other" } },
    { pending: { ...pending, revision: "other" } },
  ]) {
    rerender(card({ ...original, ...changed }));
    expect(screen.getByRole("textbox")).toHaveValue("");
  }
  rerender(card(original, currentPairingEpoch() + 1));
  expect(screen.getByRole("textbox")).toHaveValue("");
  clearPendingDrafts();
  rerender(card(original));
  expect(screen.getByRole("textbox")).toHaveValue("");
});

it("agy_p4_t24 measures escaped JSON before freezing answers and keeps oversized drafts editable", async () => {
  const fetch = mockFetchJson({ ...baseTarget, state: "applied" });
  vi.stubGlobal("fetch", fetch);
  const pending: Pending = {
    id: "bytes",
    revision: "v1",
    turn: "t1",
    type: "questions",
    choices: [],
    summary: "Questions",
    questions: Array.from({ length: 16 }, (_, i) => ({
      id: "q" + i,
      label: "Text " + i,
      values: [],
      multiple: false,
      required: true,
      allowText: true,
    })),
  };
  const view: ControlView = { ...baseTarget, phase: "blocked", allowed: ["answer"], pending };
  render(
    <PendingCard
      view={view}
      pending={pending}
      epoch={currentPairingEpoch()}
      expire={vi.fn()}
      refresh={vi.fn()}
    />
  );
  for (let i = 0; i < 16; i++) {
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: i === 0 ? "a\u0001" + "😀".repeat(1023) : "😀".repeat(1024) },
    });
    if (i < 15) fireEvent.click(screen.getByRole("button", { name: /Next/i }));
  }
  const submit = screen.getByRole("button", { name: /Submit answers/i });
  expect(submit).toBeDisabled();
  expect(screen.getByRole("alert")).toHaveTextContent("64 KiB");
  expect(fetch).not.toHaveBeenCalled();
  const input = screen.getByRole("textbox");
  expect(input).toBeEnabled();
  fireEvent.change(input, { target: { value: "\u0085 shorter \ufeff" } });
  expect(submit).toBeEnabled();
  fireEvent.click(submit);
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
  expect(JSON.parse(fetch.mock.calls[0][1].body).answers[15].freeText).toBe("shorter");
});

it.each(["cli", "app"] as const)(
  "agy_p4_t29 keeps %s approval read-only after reload",
  async (form) => {
    const { restoreChecks } = await import("../../src/mobile/antigravity/pendingDrafts");
    const pending: Pending = {
      id: "id",
      revision: "1",
      turn: "t1",
      type: "permission",
      choices: ["approve"],
      summary: "private-summary",
      questions: [],
    };
    const view: ControlView = {
      ...baseTarget,
      form,
      sessionId: "agy:" + form + ":100:17:root",
      phase: "blocked",
      allowed: ["approve"],
      pending,
    };
    const fetchMock = mockFetchJson({
      hostId: view.hostId,
      sessionId: view.sessionId,
      state: "unknown",
    });
    vi.stubGlobal("fetch", fetchMock);
    const card = (
      <PendingCard
        view={view}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );
    render(card);
    fireEvent.click(screen.getByRole("button", { name: /Allow once/i }));
    await screen.findByRole("button", { name: /Check result/i });
    const id = JSON.parse(fetchMock.mock.calls[0][1].body).actionId;
    cleanup();
    clearPendingDrafts();
    expect(JSON.stringify(sessionStorage)).toContain(id);
    expect(JSON.stringify(sessionStorage)).not.toContain("private-summary");
    restoreChecks(currentPairingEpoch(), { ...view, viewId: "other" });
    render(card);
    expect(screen.queryByRole("button", { name: /Check result/i })).toBeNull();
    cleanup();
    restoreChecks(currentPairingEpoch(), view);
    render(card);
    expect(screen.getByRole("button", { name: /Allow once/i })).toHaveProperty("disabled", true);
    expect(screen.getByRole("button", { name: /Check result/i })).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  }
);

import { PreviousDecisions } from "../../src/mobile/antigravity/PreviousDecisions";
import { useControlView } from "../../src/mobile/antigravity/useControlView";
import { confirmCheckScope } from "../../src/mobile/antigravity/markers";

it.each(["app", "cli"] as const)(
  "agy_p4_t30_viewonly restores only verified %s decisions",
  async (form) => {
    const epoch = currentPairingEpoch(),
      expire = vi.fn(),
      refresh = vi.fn();
    const scope = "a".repeat(64);
    const declaration: ControlView = {
      ...baseTarget,
      sessionId: "agy:" + form + ":100:17:root",
      form,
      phase: "busy",
      allowed: [],
      binding: undefined,
      checkScope: scope,
    };
    let response: ControlView = declaration;
    function Reload() {
      const { control } = useControlView(declaration, epoch, expire);
      if (!control) return null;
      return (
        <>
          <span>verified view</span>
          <PreviousDecisions view={control} epoch={epoch} expire={expire} />
          {control.pending && (
            <PendingCard
              view={control}
              pending={control.pending}
              epoch={epoch}
              expire={expire}
              refresh={refresh}
            />
          )}
        </>
      );
    }
    for (const kind of ["approve", "reject", "answer"] as const) {
      confirmCheckScope(scope);
      const pending: Pending = {
        id: "id",
        turn: "t1",
        revision: "1",
        type: kind === "answer" ? "questions" : "permission",
        choices: kind === "answer" ? [] : [kind],
        summary: "private decision",
        questions:
          kind === "answer"
            ? [
                {
                  id: "q",
                  label: "Question",
                  values: [],
                  required: true,
                  multiple: false,
                  allowText: true,
                },
              ]
            : [],
      };
      const view: ControlView = {
        ...declaration,
        phase: "blocked",
        binding: "ticket",
        allowed: [kind],
        pending,
      };
      const posts: string[] = [],
        gets: string[] = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (path: string, init: RequestInit) => {
          if (path.includes("/view?")) return Response.json(response);
          if (init.method === "POST") {
            posts.push(JSON.parse(String(init.body)).actionId);
            throw new Error("lost");
          }
          const url = new URL(path, "https://example.org");
          expect(url.pathname).toBe("/m/api/v1/antigravity/receipt");
          expect(init.method ?? "GET").toBe("GET");
          expect(init.body).toBeUndefined();
          expect(url.searchParams.get("session_id")).toBe(view.sessionId);
          expect(url.searchParams.get("expected_host_id")).toBe(view.hostId);
          const actionId = url.searchParams.get("action_id")!;
          gets.push(actionId);
          return Response.json({
            hostId: view.hostId,
            sessionId: view.sessionId,
            actionId,
            state: "unknown",
          });
        })
      );
      render(
        <PendingCard
          view={view}
          pending={pending}
          epoch={epoch}
          expire={expire}
          refresh={refresh}
        />
      );
      if (kind === "answer")
        fireEvent.change(screen.getByRole("textbox"), { target: { value: "private answer" } });
      fireEvent.click(
        screen.getByRole("button", {
          name: { approve: "Allow once", reject: "Reject", answer: "Submit answers" }[kind],
        })
      );
      await screen.findByRole("button", { name: "Check result" });
      expect(posts).toHaveLength(1);
      expect(JSON.stringify(sessionStorage)).not.toContain("private");
      for (const mismatch of [
        { hostId: "wrong" },
        { sessionId: "wrong" },
        { form: form === "cli" ? ("app" as const) : ("cli" as const) },
      ]) {
        cleanup();
        clearPendingDrafts();
        response = { ...declaration, ...mismatch };
        await act(async () => {
          render(<Reload />);
        });
        expect(screen.queryByText("verified view")).toBeNull();
        expect(screen.queryByRole("button", { name: "Check result" })).toBeNull();
      }
      for (const [patch, visible] of [
        [{ viewId: "other" }, false],
        [{ viewId: undefined }, false],
        [{ viewId: " " }, false],
        [{ checkScope: "" }, false],
        [{}, true],
        [{ checkScope: undefined }, true],
        [{ pending, phase: "blocked" }, true],
        [{ checkScope: "b".repeat(64) }, false],
      ] as const) {
        cleanup();
        clearPendingDrafts();
        response = { ...declaration, ...patch };
        render(<Reload />);
        await screen.findByText("verified view");
        const checks = screen.queryAllByRole("button", { name: "Check result" });
        expect(checks, JSON.stringify(patch)).toHaveLength(visible ? 1 : 0);
        expect(
          screen.queryByRole("button", { name: /Allow once|Reject|Submit answers/i })
        ).toBeNull();
        if (visible) {
          const before = gets.length;
          fireEvent.click(checks[0]);
          await waitFor(() => expect(gets).toHaveLength(before + 1));
          expect(gets.at(-1)).toBe(posts[0]);
        }
      }
      expect(gets).toEqual(Array(3).fill(posts[0]));
      expect(posts).toHaveLength(1);
      cleanup();
      clearPendingDrafts();
    }
  }
);
