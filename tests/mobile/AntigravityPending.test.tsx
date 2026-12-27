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

describe("agy_r6_pc pre-execution review", () => {
  const pending: Pending = {
    type: "preToolReadFile",
    turn: "t1",
    id: "read",
    revision: "v1",
    summary: "read_file",
    choices: ["approve", "reject"],
    questions: [],
  };
  const view: ControlView = {
    ...baseTarget,
    binding: "d-pretool-ticket.sig",
    phase: "blocked",
    pending,
    allowed: ["approve", "reject"],
    checkScope: "a".repeat(64),
    preToolRemainingMs: 12000,
    sendState: "window_busy",
    reason: "decision_pending",
    operationStatus: {
      approve: {
        availability: "ready",
        reasonCode: "ready",
        recovery: "none",
        generationRef: "g1",
      },
      reject: { availability: "ready", reasonCode: "ready", recovery: "none", generationRef: "g1" },
    },
    preToolFile: { fileName: "demo.txt", startLine: 1, endLine: 2, byteOffset: null },
  };
  function card(v: ControlView) {
    return (
      <PendingCard
        view={v}
        pending={pending}
        epoch={currentPairingEpoch()}
        expire={vi.fn()}
        refresh={vi.fn()}
      />
    );
  }
  it.each(["approve", "reject"])(
    "shows exact scope and sends %s once, with no claim of effect",
    async (kind) => {
      const fetchMock = mockFetchJson({
        hostId: "host-1",
        sessionId: baseTarget.sessionId,
        state: "accepted",
      });
      vi.stubGlobal("fetch", fetchMock);
      render(card(view));
      expect(screen.getByText(/Before execution/)).toBeTruthy();
      expect(screen.getByText("demo.txt")).toBeTruthy();
      expect(screen.getByText(/Lines 1–2/)).toBeTruthy();

      expect(fetchMock).not.toHaveBeenCalled();
      const button = screen.getByRole("button", {
        name: kind === "approve" ? /Allow once/ : /Reject/,
      });
      fireEvent.click(button);
      fireEvent.click(button);
      expect(await screen.findByText(/Forwarded.*not confirmed/)).toBeTruthy();
      expect(screen.getByRole("status")).toHaveTextContent(
        kind === "approve" ? "Your choice · Allow once" : "Your choice · Reject"
      );
      expect(fetchMock).toHaveBeenCalledTimes(1);
      const opts = fetchMock.mock.calls[0][1];
      expect(new Headers((opts as RequestInit).headers).get("X-Tuvis-Pretool")).toBe(
        "read-file-v1"
      );
      expect(JSON.parse(opts.body).kind).toBe(kind);
      expect(opts.body).not.toContain("demo.txt");
    }
  );
  it("restores only the original read-only check after the waiting card is gone", async () => {
    const { restoreChecks } = await import("../../src/mobile/antigravity/pendingDrafts");
    const fetchMock = vi.fn().mockRejectedValueOnce(new Error("lost"));
    vi.stubGlobal("fetch", fetchMock);
    render(card(view));
    fireEvent.click(screen.getByRole("button", { name: /Reject/ }));
    await screen.findByRole("button", { name: /Check result/ });
    const actionId = JSON.parse(fetchMock.mock.calls[0][1].body).actionId;
    cleanup();
    clearPendingDrafts();
    expect(JSON.stringify(sessionStorage)).not.toContain("demo.txt");
    const current: ControlView = {
      hostId: view.hostId,
      sessionId: view.sessionId,
      form: "cli",
      phase: "unknown",
      allowed: [],
      checkScope: view.checkScope,
    };
    const history = (
      <PreviousDecisions view={current} epoch={currentPairingEpoch()} expire={vi.fn()} />
    );
    restoreChecks(currentPairingEpoch(), { ...current, checkScope: "b".repeat(64) });
    render(history);
    expect(screen.queryByRole("button")).toBeNull();
    cleanup();
    restoreChecks(currentPairingEpoch(), current);
    render(history);
    fetchMock.mockResolvedValueOnce(
      Response.json({
        hostId: "host-1",
        sessionId: baseTarget.sessionId,
        actionId,
        state: "accepted",
      })
    );
    fireEvent.click(screen.getByRole("button", { name: /Check result/ }));
    expect(await screen.findByText(/Forwarded.*not confirmed/)).toBeTruthy();
    expect(fetchMock.mock.calls[1][0]).toContain("action_id=" + actionId);
    expect(fetchMock.mock.calls[1][1].body).toBeUndefined();
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
  it("preserves exact decimal byte offsets", () => {
    render(
      card({
        ...view,
        preToolFile: {
          fileName: "demo.txt",
          startLine: null,
          endLine: null,
          byteOffset: "9007199254740993",
        },
      })
    );
    expect(screen.getByText(/9007199254740993/)).toBeTruthy();
  });
  it("does not give an app, invalid file range or stale card a decision", () => {
    const ui = render(card({ ...view, form: "app" }));
    expect(screen.queryByRole("button")).toBeNull();
    ui.rerender(card({ ...view, preToolFile: { ...view.preToolFile!, endLine: 0 } }));
    expect(screen.queryByRole("button")).toBeNull();
    ui.rerender(card({ ...view, turn: "other" }));
    expect(screen.queryByRole("button")).toBeNull();
  });
  it("denies an expired pre-execution ticket before the timer callback", () => {
    render(card({ ...view, ticketDeadline: Date.now() - 1 }));
    expect(screen.queryByRole("button")).toBeNull();
  });
  it("keeps a not-sent decision distinct from the original tool outcome", async () => {
    vi.stubGlobal(
      "fetch",
      mockFetchJson({ hostId: view.hostId, sessionId: view.sessionId, state: "notSent" })
    );
    render(card(view));
    fireEvent.click(screen.getByRole("button", { name: /Reject/ }));
    expect(await screen.findByText(/not forwarded.*own rules/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Allow once/ })).toBeNull();
  });
  it("checks only the original action after losing a reply", async () => {
    const fetchMock = vi.fn().mockRejectedValueOnce(new Error("lost"));
    vi.stubGlobal("fetch", fetchMock);
    render(card(view));
    fireEvent.click(screen.getByRole("button", { name: /Reject/ }));
    const check = await screen.findByRole("button", { name: /Check result/ });
    const actionId = JSON.parse(fetchMock.mock.calls[0][1].body).actionId;
    fetchMock.mockResolvedValueOnce(
      Response.json({
        hostId: "host-1",
        sessionId: baseTarget.sessionId,
        actionId,
        state: "accepted",
      })
    );
    fireEvent.click(check);
    expect(await screen.findByText(/Forwarded.*not confirmed/)).toBeTruthy();
    expect(fetchMock.mock.calls[1][0]).toContain("action_id=" + actionId);
    expect(fetchMock.mock.calls[1][1].body).toBeUndefined();
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
  describe("pc_ticket_expiry", () => {
    afterEach(() => {
      vi.useRealTimers();
      vi.unstubAllGlobals();
    });
    function setup(outcome = "accepted") {
      vi.useFakeTimers();
      let resolve!: (response: Response) => void;
      const next = new Promise<Response>((done) => {
        resolve = done;
      });
      let reads = 0;
      const fetchMock = vi.fn(async (url: string, init: RequestInit) => {
        if (url.includes("/view?"))
          return ++reads === 1 ? Response.json({ ...view, preToolRemainingMs: 17000 }) : next;
        const actionId = init.body
          ? JSON.parse(String(init.body)).actionId
          : new URL(url, "https://test.invalid").searchParams.get("action_id");
        return Response.json({
          hostId: view.hostId,
          sessionId: view.sessionId,
          actionId,
          state: outcome,
        });
      });
      vi.stubGlobal("fetch", fetchMock);
      const declaration: ControlView = {
        hostId: view.hostId,
        sessionId: view.sessionId,
        form: "cli",
        phase: "unknown",
        allowed: [],
      };
      const epoch = currentPairingEpoch();
      const expire = vi.fn();
      function Panel({ refresh }: { refresh: number }) {
        const { control } = useControlView(declaration, epoch, expire, refresh);
        return (
          control && (
            <>
              <PreviousDecisions view={control} epoch={epoch} expire={expire} />
              {control.pending && (
                <PendingCard
                  view={control}
                  pending={control.pending}
                  epoch={epoch}
                  expire={expire}
                  refresh={vi.fn()}
                />
              )}
            </>
          )
        );
      }
      const ui = render(<Panel refresh={0} />);
      return {
        fetchMock,
        refresh: () => ui.rerender(<Panel refresh={1} />),
        renew: () =>
          resolve(
            Response.json({
              ...view,
              binding: "d-pretool-new.sig",
              pending: { ...pending, id: "other" },
              preToolFile: { ...view.preToolFile, fileName: "next.md" },
            })
          ),
      };
    }
    const advance = async (ms: number) => {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
    };
    it.each(["automatic", "manual"])(
      "removes expired controls during %s refresh without cancelling the new GET",
      async (mode) => {
        const { fetchMock, refresh, renew } = setup();
        await advance(0);
        await advance(mode === "manual" ? 14000 : 15000);
        if (mode === "manual") refresh();
        expect(fetchMock).toHaveBeenCalledTimes(2);
        await advance(mode === "manual" ? 2999 : 1999);
        expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled();
        await advance(1);
        expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull();
        expect(screen.queryByRole("button", { name: "Reject" })).toBeNull();
        expect(fetchMock.mock.calls[1][1].signal?.aborted).toBe(false);
        expect(fetchMock.mock.calls.every(([, init]) => !init.body)).toBe(true);
        renew();
        await advance(0);
        expect(screen.getByText("next.md")).toBeTruthy();
        expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled();
      }
    );
    it("does not clear an already replaced card", async () => {
      const { renew } = setup();
      await advance(0);
      await advance(15000);
      renew();
      await advance(0);
      await advance(2000);
      expect(screen.getByText("next.md")).toBeTruthy();
      expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled();
    });
    it.each(["accepted", "unknown"])(
      "keeps the original %s check read-only at expiry",
      async (state) => {
        const { fetchMock } = setup(state);
        await advance(0);
        fireEvent.click(screen.getByRole("button", { name: "Reject" }));
        await advance(0);
        for (const name of ["Allow once", "Reject"]) {
          const button = screen.getByRole("button", { name });
          expect(button).toBeDisabled();
          expect(button).toHaveClass("disabled:opacity-50");
        }
        const id = JSON.parse(String(fetchMock.mock.calls[1][1].body)).actionId;
        await advance(15000);
        await advance(2000);
        expect(screen.queryByRole("button", { name: "Reject" })).toBeNull();
        fireEvent.click(screen.getByRole("button", { name: "Check result" }));
        await advance(0);
        expect(fetchMock.mock.calls.at(-1)?.[0]).toContain("action_id=" + id);
        expect(fetchMock.mock.calls.filter(([, init]) => init.body)).toHaveLength(1);
        expect(
          screen.getByText(state === "accepted" ? /Forwarded.*not confirmed/ : /Result unknown/)
        ).toBeTruthy();
      }
    );
  });
});
