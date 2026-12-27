import { useEffect, useMemo, useRef, useState } from "react";
import i18n from "../../i18n";
import { newActionId } from "../codexIpcApi";
import { currentPairingEpoch } from "../pairing-epoch";
import { MAX_FEEDBACK_BYTES, utf8Bytes, validGroup, validQuestions, trimAnswer } from "./answers";
import {
  actionSizeError,
  getAgyReceipt,
  ownsReceipt,
  pendingEnabled,
  preToolFile,
  revoked,
  sendAgy,
  type ActionRequest,
  type Answer,
  type ControlView,
  type Pending,
  type Receipt,
} from "./api";
import {
  emptyPendingDraft,
  pendingScopeKey,
  readPendingSlot,
  writePendingSlot,
  type PendingDraftAnswer,
  type PendingSlotState,
} from "./pendingDrafts";

type Props = {
  view: ControlView;
  pending: Pending;
  renewing?: boolean;
  epoch: number;
  expire: () => void;
  refresh: () => void;
};

export function PendingCard(props: Props) {
  const { epoch, view, pending } = props;
  const scopeKey = useMemo(() => pendingScopeKey(epoch, view, pending), [epoch, view, pending]);
  return <PendingContent key={scopeKey} {...props} scopeKey={scopeKey} />;
}

function PendingContent({
  view,
  pending,
  epoch,
  expire,
  refresh,
  renewing = false,
  scopeKey,
}: Props & { scopeKey: string }) {
  const questions = useMemo(
    () => (validQuestions(pending.questions) ? pending.questions : []),
    [pending.questions]
  );
  const [, setVersion] = useState(0);
  const [busy, setBusy] = useState(false);
  const inflight = useRef<AbortController | null>(null);

  const bump = () => setVersion((v) => v + 1);
  const slot: PendingSlotState = readPendingSlot(scopeKey) ?? {
    drafts: [],
    pageIndex: 0,
    feedback: "",
  };

  useEffect(() => {
    setBusy(false);
    return () => {
      inflight.current?.abort();
      inflight.current = null;
    };
  }, [scopeKey, view.binding, renewing]);

  const currentDrafts: PendingDraftAnswer[] = useMemo(() => {
    if (slot.drafts.length === questions.length) return slot.drafts;
    return questions.map(() => emptyPendingDraft());
  }, [slot.drafts, questions]);

  const pageIndex = Math.min(Math.max(0, slot.pageIndex), Math.max(0, questions.length - 1));
  const feedback = slot.feedback;
  const state = slot.state;
  const pendingActionId = slot.actionId;

  const preTool = pending.type === "preToolReadFile";
  const canDo = (op: ActionRequest["kind"]) => pendingEnabled(view, pending, op);

  function updateDraft(index: number, patch: Partial<PendingDraftAnswer>) {
    const base =
      slot.drafts.length === questions.length
        ? slot.drafts
        : questions.map(() => emptyPendingDraft());
    const next = base.map((item, idx) => (idx === index ? { ...item, ...patch } : item));
    writePendingSlot(scopeKey, { drafts: next });
    bump();
  }

  function clearCurrentQuestion(index: number) {
    updateDraft(index, emptyPendingDraft());
  }

  function discardAllDrafts() {
    writePendingSlot(scopeKey, {
      drafts: questions.map(() => emptyPendingDraft()),
      feedback: "",
      pageIndex: 0,
    });
    bump();
  }

  function applyReceipt(actionId: string, receipt: Receipt) {
    if (
      !ownsReceipt(
        { expectedHostId: view.hostId, sessionId: view.sessionId, actionId },
        receipt,
        epoch,
        currentPairingEpoch()
      )
    ) {
      writePendingSlot(scopeKey, { state: "unknown" });
      bump();
      return;
    }
    if (preTool && !["accepted", "unknown", "checking", "notSent"].includes(receipt.state)) {
      writePendingSlot(scopeKey, { state: "unknown" });
      bump();
      return;
    }
    const terminal = receipt.state === "applied" || receipt.state === "notSent";
    writePendingSlot(scopeKey, {
      state: receipt.state,
      actionId: terminal ? undefined : actionId,
    });
    bump();
    if (receipt.state === "applied") refresh();
  }

  async function submitDecision(req: ActionRequest) {
    if (
      renewing ||
      actionSizeError(req) ||
      epoch !== currentPairingEpoch() ||
      busy ||
      inflight.current ||
      readPendingSlot(scopeKey)?.actionId ||
      !canDo(req.kind) ||
      pendingActionId
    )
      return;
    const controller = new AbortController();
    inflight.current = controller;
    setBusy(true);
    writePendingSlot(scopeKey, { actionId: req.actionId, kind: req.kind, state: "checking" });
    bump();
    try {
      const receipt = await sendAgy(req, controller.signal);
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      applyReceipt(req.actionId, receipt);
    } catch (error) {
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      writePendingSlot(scopeKey, { state: "unknown" });
      bump();
      if (revoked(error)) expire();
    } finally {
      if (inflight.current === controller) {
        inflight.current = null;
        setBusy(false);
      }
    }
  }

  async function checkOriginalReceipt() {
    if (epoch !== currentPairingEpoch() || busy || !pendingActionId) return;
    const actionId = pendingActionId;
    const controller = new AbortController();
    inflight.current = controller;
    setBusy(true);
    try {
      const receipt = await getAgyReceipt(view.hostId, view.sessionId, actionId, controller.signal);
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      applyReceipt(actionId, receipt);
    } catch (error) {
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      writePendingSlot(scopeKey, { state: "unknown" });
      bump();
      if (revoked(error)) expire();
    } finally {
      if (inflight.current === controller) {
        inflight.current = null;
        setBusy(false);
      }
    }
  }

  const normalizedAnswers: Answer[] = useMemo(
    () =>
      questions.map((q, idx) => {
        const d = currentDrafts[idx] ?? emptyPendingDraft();
        const trimmed = trimAnswer(d.freeText);
        if (d.skip) return { questionId: q.id, values: [], skip: true };
        if (trimmed) return { questionId: q.id, values: [], freeText: trimmed };
        return { questionId: q.id, values: d.values };
      }),
    [questions, currentDrafts]
  );

  const answersValid = pending.type === "questions" && validGroup(questions, normalizedAnswers);

  const oversized =
    answersValid &&
    !!actionSizeError({
      expectedHostId: view.hostId,
      sessionId: view.sessionId,
      binding: view.binding ?? "",
      actionId: "00000000-0000-4000-8000-000000000000",
      kind: "answer",
      turn: pending.turn,
      id: pending.id,
      revision: pending.revision,
      answers: normalizedAnswers,
    });
  const validPendingIdentity =
    typeof pending.id === "string" &&
    pending.id.length > 0 &&
    typeof pending.revision === "string" &&
    pending.revision.length > 0 &&
    typeof pending.turn === "string" &&
    pending.turn.length > 0 &&
    (preTool ||
      pending.type === "permission" ||
      pending.type === "questions" ||
      pending.type === "plan");
  if (!validPendingIdentity) return null;

  const feedbackValid =
    trimAnswer(feedback).length > 0 &&
    utf8Bytes(feedback) <= MAX_FEEDBACK_BYTES &&
    !feedback.includes("\0");

  const statusNode = state && (
    <p role="status" className="text-xs text-[var(--mut)]">
      {preTool && (slot.kind === "approve" || slot.kind === "reject") && (
        <span className="block font-medium">
          {i18n.t("mobile.antigravity.pendingCard.yourChoice", {
            choice: i18n.t(
              slot.kind === "approve"
                ? "mobile.antigravity.pendingCard.allowOnce"
                : "mobile.antigravity.pendingCard.reject"
            ),
          })}
        </span>
      )}
      {preTool && state === "accepted"
        ? i18n.t("mobile.antigravity.pendingCard.forwarded")
        : preTool && state === "notSent"
          ? i18n.t("mobile.antigravity.pendingCard.notForwarded")
          : i18n.t(`mobile.antigravity.pendingCard.state.${state}`)}
    </p>
  );

  const unknownCheckNode = pendingActionId && !busy && (
    <button
      type="button"
      disabled={renewing || busy}
      onClick={() => void checkOriginalReceipt()}
      className="min-h-10 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium"
    >
      {i18n.t("mobile.antigravity.pendingCard.checkResult")}
    </button>
  );

  if (pending.type === "permission" || preTool) {
    const file = preTool ? preToolFile(view) : undefined;
    if (preTool && (!file || view.form !== "cli")) return null;
    const closed = preTool && state === "notSent";
    const canApprove = !closed && canDo("approve");
    const canReject = !closed && canDo("reject");
    return (
      <section
        aria-label={i18n.t("mobile.antigravity.pendingCard.approvalTitle")}
        className="mx-4 my-2 max-h-[52dvh] shrink-0 space-y-3 overflow-y-auto rounded-xl border border-[var(--stroke-subtle)] bg-[var(--surface-tint)] p-3"
      >
        <div className="space-y-1">
          <h2 className="text-xs font-semibold">
            {i18n.t(
              file
                ? "mobile.antigravity.pendingCard.beforeExecution"
                : "mobile.antigravity.pendingCard.approvalTitle"
            )}
          </h2>
          {file ? (
            <>
              <bdi className="block text-sm [overflow-wrap:anywhere] whitespace-pre-wrap">
                {file.fileName}
              </bdi>
              <p className="text-xs">
                {file.byteOffset !== null
                  ? i18n.t("mobile.antigravity.pendingCard.offset", { offset: file.byteOffset })
                  : file.startLine !== null && file.endLine !== null
                    ? i18n.t("mobile.antigravity.pendingCard.lines", {
                        start: file.startLine,
                        end: file.endLine,
                      })
                    : file.startLine !== null
                      ? i18n.t("mobile.antigravity.pendingCard.fromLine", { start: file.startLine })
                      : file.endLine !== null
                        ? i18n.t("mobile.antigravity.pendingCard.throughLine", {
                            end: file.endLine,
                          })
                        : i18n.t("mobile.antigravity.pendingCard.defaultRange")}
              </p>
              <p className="text-xs">{i18n.t("mobile.antigravity.pendingCard.beforeHint")}</p>
            </>
          ) : (
            <p className="text-sm [overflow-wrap:anywhere] whitespace-pre-wrap">
              {pending.summary}
            </p>
          )}
        </div>
        {(canApprove || canReject) && (
          <div className="flex flex-wrap gap-2">
            {canApprove && (
              <button
                type="button"
                disabled={renewing || busy || !!pendingActionId}
                onClick={() =>
                  void submitDecision({
                    expectedHostId: view.hostId,
                    sessionId: view.sessionId,
                    binding: view.binding!,
                    actionId: newActionId(),
                    kind: "approve",
                    turn: pending.turn,
                    id: pending.id,
                    revision: pending.revision,
                  })
                }
                className="min-h-10 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium text-[var(--accent-label)] disabled:cursor-not-allowed disabled:opacity-50"
              >
                {i18n.t("mobile.antigravity.pendingCard.allowOnce")}
              </button>
            )}
            {canReject && (
              <button
                type="button"
                disabled={renewing || busy || !!pendingActionId}
                onClick={() =>
                  void submitDecision({
                    expectedHostId: view.hostId,
                    sessionId: view.sessionId,
                    binding: view.binding!,
                    actionId: newActionId(),
                    kind: "reject",
                    turn: pending.turn,
                    id: pending.id,
                    revision: pending.revision,
                  })
                }
                className="min-h-10 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-50"
              >
                {i18n.t("mobile.antigravity.pendingCard.reject")}
              </button>
            )}
          </div>
        )}
        {statusNode}
        {unknownCheckNode}
      </section>
    );
  }

  if (pending.type === "questions") {
    const q = questions[pageIndex];
    const d = currentDrafts[pageIndex] ?? emptyPendingDraft();
    const canAnswer = canDo("answer");
    const canSkip = !!q && !q.required && q.allowSkip === true;
    return (
      <section
        aria-label={i18n.t("mobile.antigravity.pendingCard.questionsTitle")}
        className="mx-4 my-2 max-h-[52dvh] shrink-0 space-y-3 overflow-y-auto rounded-xl border border-[var(--stroke-subtle)] bg-[var(--surface-tint)] p-3"
      >
        <div className="flex items-center justify-between gap-2">
          <h2 className="text-xs font-semibold">
            {i18n.t("mobile.antigravity.pendingCard.questionsTitle")}
          </h2>
          {questions.length > 0 && (
            <span className="text-xs text-[var(--mut)] tabular-nums">
              {pageIndex + 1} / {questions.length}
            </span>
          )}
        </div>
        {q && (
          <div className="space-y-2">
            <p className="text-sm [overflow-wrap:anywhere]">{q.label}</p>
            <div className="space-y-1.5">
              {q.values.map((val) => {
                const checked = d.values.includes(val);
                return (
                  <label key={val} className="flex min-h-9 items-center gap-2 text-xs">
                    <input
                      type={q.multiple ? "checkbox" : "radio"}
                      name={`agy-q-${scopeKey}-${q.id}`}
                      checked={checked}
                      disabled={busy || !!pendingActionId}
                      onChange={() => {
                        if (q.multiple) {
                          const nextVals = checked
                            ? d.values.filter((v) => v !== val)
                            : [...d.values, val];
                          updateDraft(pageIndex, { values: nextVals, freeText: "", skip: false });
                        } else {
                          updateDraft(pageIndex, { values: [val], freeText: "", skip: false });
                        }
                      }}
                    />
                    <span className="[overflow-wrap:anywhere]">{val}</span>
                  </label>
                );
              })}
            </div>
            {q.allowText && (
              <input
                type="text"
                value={d.freeText}
                disabled={busy || !!pendingActionId}
                placeholder={i18n.t("mobile.antigravity.pendingCard.freeTextPlaceholder")}
                onChange={(e) =>
                  updateDraft(pageIndex, {
                    freeText: e.target.value,
                    values: [],
                    skip: false,
                  })
                }
                className="min-h-10 w-full rounded-lg border border-[var(--stroke-subtle)] bg-[var(--surface-conversation)] px-3 text-xs"
              />
            )}
            {canSkip && (
              <label className="flex min-h-9 items-center gap-2 text-xs text-[var(--mut)]">
                <input
                  type="checkbox"
                  checked={d.skip}
                  disabled={busy || !!pendingActionId}
                  onChange={(e) =>
                    updateDraft(pageIndex, {
                      skip: e.target.checked,
                      values: [],
                      freeText: "",
                    })
                  }
                />
                <span>{i18n.t("mobile.antigravity.pendingCard.skip")}</span>
              </label>
            )}
          </div>
        )}
        <div className="flex flex-wrap items-center gap-2">
          {questions.length > 1 && (
            <>
              <button
                type="button"
                disabled={pageIndex === 0}
                onClick={() => {
                  writePendingSlot(scopeKey, { pageIndex: Math.max(0, pageIndex - 1) });
                  bump();
                }}
                className="min-h-9 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-2.5 text-xs"
              >
                {i18n.t("mobile.antigravity.pendingCard.previous")}
              </button>
              <button
                type="button"
                disabled={pageIndex >= questions.length - 1}
                onClick={() => {
                  writePendingSlot(scopeKey, {
                    pageIndex: Math.min(questions.length - 1, pageIndex + 1),
                  });
                  bump();
                }}
                className="min-h-9 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-2.5 text-xs"
              >
                {i18n.t("mobile.antigravity.pendingCard.next")}
              </button>
            </>
          )}
          <button
            type="button"
            disabled={renewing || busy || !!pendingActionId}
            onClick={() => clearCurrentQuestion(pageIndex)}
            className="min-h-9 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-2.5 text-xs"
          >
            {i18n.t("mobile.antigravity.pendingCard.clear")}
          </button>
          <button
            type="button"
            disabled={renewing || busy || !!pendingActionId}
            onClick={discardAllDrafts}
            className="min-h-9 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-2.5 text-xs"
          >
            {i18n.t("mobile.antigravity.pendingCard.discard")}
          </button>
          {oversized && <p role="alert">{i18n.t("mobile.antigravity.pendingCard.oversized")}</p>}
          {canAnswer && (
            <button
              type="button"
              disabled={renewing || oversized || busy || !!pendingActionId || !answersValid}
              onClick={() =>
                void submitDecision({
                  expectedHostId: view.hostId,
                  sessionId: view.sessionId,
                  binding: view.binding!,
                  actionId: newActionId(),
                  kind: "answer",
                  turn: pending.turn,
                  id: pending.id,
                  revision: pending.revision,
                  answers: normalizedAnswers,
                })
              }
              className="ml-auto min-h-10 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium text-[var(--accent-label)] disabled:opacity-50"
            >
              {i18n.t("mobile.antigravity.pendingCard.submitAnswers")}
            </button>
          )}
        </div>
        {statusNode}
        {unknownCheckNode}
      </section>
    );
  }

  // plan review card
  const hasFullPlan =
    view.form === "cli" &&
    pending.planFullContent === true &&
    typeof pending.planText === "string" &&
    pending.planText.trim().length > 0;
  const canAcceptPlan = hasFullPlan && canDo("acceptPlan");
  const canReturnPlan = hasFullPlan && canDo("returnPlan");

  return (
    <section
      aria-label={i18n.t("mobile.antigravity.pendingCard.planTitle")}
      className="mx-4 my-2 max-h-[52dvh] shrink-0 space-y-3 overflow-y-auto rounded-xl border border-[var(--stroke-subtle)] bg-[var(--surface-tint)] p-3"
    >
      <div className="space-y-1">
        <h2 className="text-xs font-semibold">
          {i18n.t("mobile.antigravity.pendingCard.planTitle")}
        </h2>
        <p className="text-sm [overflow-wrap:anywhere] whitespace-pre-wrap">{pending.summary}</p>
      </div>
      {hasFullPlan ? (
        <pre className="max-h-60 overflow-auto rounded-lg border border-[var(--stroke-subtle)] bg-[var(--surface-conversation)] p-2 text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">
          {pending.planText}
        </pre>
      ) : (
        <p className="text-xs text-[var(--mut)]">
          {i18n.t("mobile.antigravity.pendingCard.planIncomplete")}
        </p>
      )}
      {canReturnPlan && (
        <textarea
          rows={2}
          value={feedback}
          disabled={busy || !!pendingActionId}
          placeholder={i18n.t("mobile.antigravity.pendingCard.planFeedbackPlaceholder")}
          onChange={(e) => {
            writePendingSlot(scopeKey, { feedback: e.target.value });
            bump();
          }}
          className="w-full rounded-lg border border-[var(--stroke-subtle)] bg-[var(--surface-conversation)] px-3 py-2 text-xs"
        />
      )}
      {(canAcceptPlan || canReturnPlan) && (
        <div className="flex flex-wrap gap-2">
          {canAcceptPlan && (
            <button
              type="button"
              disabled={renewing || busy || !!pendingActionId}
              onClick={() =>
                void submitDecision({
                  expectedHostId: view.hostId,
                  sessionId: view.sessionId,
                  binding: view.binding!,
                  actionId: newActionId(),
                  kind: "acceptPlan",
                  turn: pending.turn,
                  id: pending.id,
                  revision: pending.revision,
                })
              }
              className="min-h-10 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium text-[var(--accent-label)]"
            >
              {i18n.t("mobile.antigravity.pendingCard.approvePlan")}
            </button>
          )}
          {canReturnPlan && (
            <button
              type="button"
              disabled={renewing || busy || !!pendingActionId || !feedbackValid}
              onClick={() =>
                void submitDecision({
                  expectedHostId: view.hostId,
                  sessionId: view.sessionId,
                  binding: view.binding!,
                  actionId: newActionId(),
                  kind: "returnPlan",
                  turn: pending.turn,
                  id: pending.id,
                  revision: pending.revision,
                  feedback: trimAnswer(feedback),
                })
              }
              className="min-h-10 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium disabled:opacity-50"
            >
              {i18n.t("mobile.antigravity.pendingCard.returnPlan")}
            </button>
          )}
        </div>
      )}
      {statusNode}
      {unknownCheckNode}
    </section>
  );
}
