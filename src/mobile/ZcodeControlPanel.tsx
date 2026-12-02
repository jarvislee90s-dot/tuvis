// ZCode 统一控制面板（T7.2 Slice B1a）：手机端最小发送面。
//
// 纪律（与 T7.2 计划 / useZcodeControl 对齐）：
// - 连接态只来自 hook 的官方 GET；未确认一律 `unknown`，已保存链接绝不当成已连接
//   （文案里也不出现「已连接 / 已配对」这类断言性措辞）。
// - 发送只走官方 tagged send（hook.submit → POST /m/api/v1/zcode/actions），
//   **不**回退旧 `session-send`、无头 CLI 或终端按键。
// - 回执如实：accepted=已受理（≠ 已生效），confirmed 才显示已生效，unknown 保持中性；
//   send_failed/rejected/unknown 保留草稿、不自动重发。就地原因只展示本地化文案，
//   `data-reason-code` 才是冻结错误码本身。
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ClipboardEvent as ReactClipboardEvent,
} from "react";
import { flushSync } from "react-dom";
import { Plus } from "lucide-react";
import QuestionDock from "./QuestionDock";
import i18n from "@/i18n";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";
import {
  isZcodeErrorCode,
  enqueueZcodeMessage,
  editZcodeQueuedMessage,
  getZcodeQueueRecovery,
  acknowledgeZcodeQueueRecovery,
  getZcodeEditSnapshot,
  getGuardedZcodeAction,
  getGuardedZcodeEnqueue,
  prioritizeZcodeMessage,
  resumeZcodeLocalQueue,
  retractZcodeQueuedMessage,
  type CollaborationMode,
  type EditResult,
  type QueueRecoveryView,
  type ActionReceipt,
  type ConnectionView,
  type ControlAction,
  type HeldQueueChoice,
  type HeldQueueDisposition,
  type QueueView,
  type SelectionFieldIntent,
  type SessionView,
  type ZcodeErrorCode,
  ZcodeControlApiError,
} from "@/lib/api/zcodeControl";
import useZcodeControl, { ZCODE_SUBMIT_TIMEOUT_MS } from "./useZcodeControl";
import ZcodeLocalQueuePanel, { type ZcodeLocalQueueJumpPath } from "./ZcodeLocalQueuePanel";
import { zcodeQueuePreview } from "./zcode-local-queue-state";
import { resolveModelChoice } from "./zcode-selection-state";
import { newActionId } from "./codexIpcApi";
import ZcodePendingCard, {
  STATUS_KEYS,
  isPendingPlanApproval,
  pendingDomId,
  zcodeReasonText,
} from "./ZcodePendingCard";
import ZcodeQueuePanel, { dispatchWritable } from "./ZcodeQueuePanel";
import { deriveZcodePrimaryAction } from "./zcode-primary-action";
// T11：共享发送／终止主位（视觉与结构单点；ZCode 的 send/stop 能力门仍在
// deriveZcodePrimaryAction；D23 队列收敛见下方本地待发插队能力门）
import ComposerPrimaryAction, { type PrimaryActionResult } from "./ComposerPrimaryAction";
import {
  attachmentMarkup,
  isImageFile,
  newAttachmentId,
  type PendingAttachment,
} from "./attachments";
import { currentPairingEpoch, isPairingEpochCurrent, subscribePairingEpoch } from "./pairing-epoch";
import type { WorkspacePendingSend, WorkspaceSendBinding } from "./workspace-state";
import { ApiError, fetchZcodeControl, postZcodeTakeover, uploadAttachment } from "./api";
// T08：共享会话选项槽（ZCode 的协作模式独立于 provider/model/thought）
import SessionOptionsSlot, {
  ZCODE_OPTION_KEYS,
  projectZcodeOptions,
  reduceZcodeDraft,
  resolveZcodeSelection,
  type SessionOptionChange,
  type SessionOptionWriteOutcome,
} from "./SessionOptions";

interface ZcodeControlPanelBaseProps {
  /** 会话原 ID（服务端按它绑定 ZCode 会话；手机不自报 workspace） */
  sessionId: string;
  /** T08：会话选项 Sheet 的会话归属展示（缺省用会话 ID）；只作展示。 */
  sessionLabel?: string;
  /** 会话来源给出的项目目录；缺失或空值时不开放附件上传。 */
  projectPath?: string | null;
  /** T06 修复：发送/队列被阻断、发送失败或结果未知时上报 true，供工作区在乙隐藏
   *  时强调「进入对话」入口。未提供时行为不变。 */
  onAttentionChange?: (attention: boolean) => void;
  /** R06：App 工作区的草稿版本与原 key 条件清稿入口（需成对提供）。 */
  draftVersion?: number;
  onClearSubmittedDraft?: (submittedVersion: number) => void;
  /** C07：会话工作区持有的附件批次（与 onAttachmentsChange 成对提供）。
   *  传入后附件归会话工作区所有：切会话/重挂不丢已就绪批次。 */
  attachments?: PendingAttachment[];
  attachmentStoreIdentity?: object;
  pendingSend?: WorkspacePendingSend | null;
  workspaceSendBinding?: WorkspaceSendBinding;
  /** **C07**：App 已确认的 hostId（冻结进 pendingSend 供重挂只读核对）。 */
  expectedHostId?: string;
  onAttachmentsChange?: (
    value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])
  ) => void;
}

/** T05：受控草稿只能是「值 + 写回」成对出现（union 拒绝半套 props）；
 *  运行时只传一半时两者都忽略，退回面板内部 state。 */
type ZcodeControlPanelDraftProps =
  | { draftText?: undefined; onDraftTextChange?: undefined }
  | {
      /** 受控草稿值（传入后草稿归会话工作区，返回看板 / A→B→A 可恢复） */
      draftText: string;
      /** 草稿写回（与 MessageComposer 同签名，支持函数式更新） */
      onDraftTextChange: (value: import("react").SetStateAction<string>) => void;
    };

type ZcodeControlPanelProps = ZcodeControlPanelBaseProps & ZcodeControlPanelDraftProps;

/**
 * 队列事务的「新鲜证据」预算（计划 §5.3）：`accepted` 只是**已受理**，撤回是否真的
 * 生效只能靠随后的权威 GET 判定。4s 内拿不到新鲜投影 → `uncertain`（不回填、不重发），
 * 这是刻意选的「宁可让用户人工核对，也不把可能已执行的消息再编辑一遍」。
 */
const QUEUE_CONFIRM_TIMEOUT_MS = 4000;
const QUEUE_CONFIRM_POLL_MS = 200;

/** 队列动作的可见结果（文案按 state 取键，错误态另挂冻结码）。 */
type QueueNotice =
  | { state: "not-queued"; original?: string }
  | { state: "stale" }
  | { state: "unchanged" }
  | { state: "uncertain"; original?: string }
  | { state: "error"; reason: string };

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 传输/回执异常 → 冻结原因码（与 hook 同口径：网络层 offline，其余 unknown）。 */
function queueErrorCode(error: unknown): ZcodeErrorCode | "unknown" {
  if (error instanceof ZcodeControlApiError) {
    return error.code ?? (error.status === null ? "offline" : "unknown");
  }
  return "unknown";
}

function isKnownPreDispatchError(error: unknown, kind: "send" | "enqueue"): boolean {
  if (!(error instanceof ZcodeControlApiError)) return false;
  if (error.status === 400)
    return (
      error.code === "payload_too_large" || (kind === "send" && error.code === "invalid_action")
    );
  if (error.status === 404) return error.code === "no_session" || error.code === "target_ambiguous";
  if (error.status === 409) {
    return (
      error.code === "not_ready" ||
      (kind === "send" &&
        (error.code === "stale_generation" ||
          error.code === "needs_evidence" ||
          error.code === "queue_refresh_required"))
    );
  }
  return false;
}

/**
 * 会话选项写入异常的**确定度**分类（T08 fix 1）：
 * - 本地同帧闸 `zcode_action_busy`：请求根本没发出 → `failed`（可安全重试）；
 * - 传输层失败（status=null）/ 5xx：结果未知，可能已在宿主生效 → `unknown`；
 * - 4xx 明确拒绝：`failed`（服务端未受理）。
 * 未知态绝不显示成「修改失败」，避免用户重试造成双写。
 */
export function zcodeOptionWriteState(error: unknown): "failed" | "unknown" {
  if (error instanceof Error && error.message === "zcode_action_busy") return "failed";
  if (error instanceof ZcodeControlApiError) {
    if (error.status === null || error.status >= 500) return "unknown";
    if (error.status >= 400) return "failed";
    return "unknown";
  }
  return "unknown";
}

/** 会话选项写入异常的可见文案（busy 单独说清「另一操作进行中」）。 */
export function zcodeOptionErrorMessage(error: unknown): string {
  if (error instanceof Error && error.message === "zcode_action_busy") {
    return i18n.t("mobile.sessionOptions.actionBusy");
  }
  if (error instanceof ZcodeControlApiError) {
    return zcodeReasonText(queueErrorCode(error));
  }
  return i18n.t("mobile.zcodeControl.reasonUnknown");
}

/**
 * 冻结原因码 → 本地化文案键。词表随待处理卡一起下沉到
 * [`ZcodePendingCard`](./ZcodePendingCard.tsx)（面板消费该组件，词表留在面板会形成
 * 循环 import）；此处按原名 re-export，既有导入方与测试不受影响。
 */
export { ZCODE_REASON_KEYS, zcodeReasonText } from "./ZcodePendingCard";

/**
 * 写面硬门：`connection.state === "paired"` **且** `session.ready === true` 才放行。
 * 返回 null = 可写；否则返回冻结原因码（陈旧投影/未配对连接一律零写）。
 * `connecting` 等配对前态不在冻结码表内 → 统一按 `not_ready` 呈现。
 */
function actionGateReason(
  connection: ConnectionView | null,
  session: SessionView | null
): string | null {
  if (connection === null) return "unknown";
  if (connection.state !== "paired") {
    if (isZcodeErrorCode(connection.reasonCode)) return connection.reasonCode;
    if (isZcodeErrorCode(connection.state)) return connection.state;
    return "not_ready";
  }
  if (session === null || !session.ready) return "not_ready";
  return null;
}

export default function ZcodeControlPanel({
  sessionId,
  sessionLabel,
  projectPath,
  draftText,
  onDraftTextChange,
  onAttentionChange,
  draftVersion,
  onClearSubmittedDraft,
  attachments: sharedAttachments,
  attachmentStoreIdentity,
  pendingSend,
  workspaceSendBinding,
  expectedHostId,
  onAttachmentsChange,
}: ZcodeControlPanelProps) {
  const {
    connection,
    session,
    localQueue,
    reason,
    submitting,
    draftCleared,
    submit,
    refresh,
    refreshLocalQueue,
  } = useZcodeControl(sessionId, workspaceSendBinding?.operationScope);
  // T05：可选受控草稿——父层（SessionDetail）传入会话工作区草稿时由它持有；
  // 未传时沿用面板内部 state，既有用法零变化。半套 props（只值或只回调）一律
  // 忽略，避免「显示受控值但写回落到内部 state」的假受控。
  const [localDraft, setLocalDraft] = useState("");
  const controlledDraft =
    draftText !== undefined && onDraftTextChange !== undefined
      ? { draftText, onDraftTextChange }
      : null;
  const draft = controlledDraft?.draftText ?? localDraft;
  const setDraft = controlledDraft?.onDraftTextChange ?? setLocalDraft;
  const versionedDraft =
    draftVersion !== undefined && onClearSubmittedDraft !== undefined
      ? { version: draftVersion, clear: onClearSubmittedDraft }
      : null;
  const hasVersionedDraft = versionedDraft !== null;
  /**
   * `inputRouting.mode="choice"` + 非空队列：发送前必须让用户显式选择旧队列处置
   * （保留/清空/取消）。默认焦点在「保留」，清空是破坏性操作绝不默认。
   */
  const [unboundUnknownTargets, setUnboundUnknownTargets] = useState<ReadonlySet<string>>(
    () => new Set()
  );
  const [heldQueuePrompt, setHeldQueuePrompt] = useState(false);
  const heldQueueOwnerRef = useRef<number | null>(null);
  const heldQueueSnapshotRef = useRef<{
    draft: string;
    draftRevision: number;
    draftVersion: number | undefined;
    attachments: string;
    queue: string;
    generation: number;
    routing: string | undefined;
    outbox: boolean;
  } | null>(null);
  const heldQueueSequenceRef = useRef(0);
  const [heldQueueChanged, setHeldQueueChanged] = useState(false);
  const heldQueueKeepRef = useRef<HTMLButtonElement | null>(null);
  const [receipt, setReceipt] = useState<ActionReceipt | null>(null);
  /** 组件是否仍挂载：探测在途时卸载 ⇒ 立即停止（不再 setState、不再发 GET）。 */
  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);
  /** 已保存的官方链接（只读 GET /m/api/v1/official-control；读不到 → null = 不挂入口）。 */
  const [officialUrl, setOfficialUrl] = useState<string | null>(null);
  /** 同帧双击闸：一次用户动作只允许一个在途 POST（双击不产生第二个 actionId）。 */
  const inFlightRef = useRef(false);
  /** 最近一次 send 提交的原文：accepted 迟到时只清这份，不碰回执到达前续写的草稿。 */
  const submittedDraftRef = useRef<string | null>(null);
  /** 草稿即时值（effect 之外也要读最新值，避免闭包拿到旧草稿）。 */
  const draftRef = useRef(draft);
  const draftRevisionRef = useRef(0);
  /** 最新写回口（受控时父层回调可能随渲染换身份；ref 保持 updateDraft 自身稳定，
   *  避免下方「换会话清草稿」effect 因回调身份变化反复清稿）。 */
  const setDraftRef = useRef(setDraft);
  useEffect(() => {
    setDraftRef.current = setDraft;
  }, [setDraft]);
  // 受控值可能由父层恢复（返回会话）：ref 与草稿保持同值
  useEffect(() => {
    if (draftRef.current !== draft) draftRevisionRef.current += 1;
    draftRef.current = draft;
  }, [draft]);
  // 三轮 C：附件态（与 MessageComposer 同一上传管线/条目形状/引用约定）。
  // C07：成对提供 sharedAttachments + onAttachmentsChange 时，附件批次归会话工作区
  // 所有（切会话/重挂不丢已就绪批次与在途状态）；半套 props 退回组件内 state。
  const [localAttachments, setLocalAttachments] = useState<PendingAttachment[]>([]);
  const pairingEpoch = useSyncExternalStore(
    subscribePairingEpoch,
    currentPairingEpoch,
    currentPairingEpoch
  );
  const attachmentTargetKey = JSON.stringify([pairingEpoch, sessionId, projectPath]);
  const controlledAttachments =
    sharedAttachments !== undefined && onAttachmentsChange !== undefined
      ? { value: sharedAttachments, set: onAttachmentsChange }
      : null;
  const allAttachments = controlledAttachments?.value ?? localAttachments;
  const writeAttachments = controlledAttachments?.set ?? setLocalAttachments;
  const belongsToTarget = useCallback(
    (attachment: PendingAttachment) => {
      const owner = attachment.zcodeOwner;
      return (
        owner !== undefined &&
        owner.pairingEpoch === pairingEpoch &&
        owner.sessionId === sessionId &&
        owner.projectPath === projectPath
      );
    },
    [pairingEpoch, sessionId, projectPath]
  );
  const attachments = allAttachments.filter(belongsToTarget);
  const setAttachments = useCallback(
    (value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])) => {
      writeAttachments((all) => {
        const current = all.filter(belongsToTarget);
        const next = typeof value === "function" ? value(current) : value;
        return [...all.filter((attachment) => !belongsToTarget(attachment)), ...next];
      });
    },
    [writeAttachments, belongsToTarget, pairingEpoch, sessionId, projectPath]
  );
  // 渲染期写 ref 被 react-hooks 规则禁止：同步镜像改在 effect（发送读 refs 语义不变）。
  const attachmentsRef = useRef<PendingAttachment[]>([]);
  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);
  // C07：重挂后工作区里残留的 uploading 条目 XHR 已不存在 → 挂载时一次性归一为
  // failed（与 MessageComposer 同口径）；本次运行中新选的文件不受影响。
  const interruptedSweepDoneRef = useRef(false);
  useEffect(() => {
    if (interruptedSweepDoneRef.current) return;
    if (controlledAttachments === null) return;
    interruptedSweepDoneRef.current = true;
    if (!attachments.some((attachment) => attachment.status === "uploading")) return;
    // C07：只有**没有活租约**的 uploading 才是重挂残留。同 store 另一面板仍在
    // 进行的上传持有租约，绝不能被这里的挂载扫描标失败。
    const live = workspaceSendBinding?.liveAttachmentUploads() ?? new Map<string, string>();
    setAttachments((prev) =>
      prev.map((attachment) =>
        attachment.status === "uploading" &&
        !(
          workspaceSendBinding?.ownsAttachmentUpload(
            attachment.id,
            attachment.zcodeUploadAttempt ?? ""
          ) ?? false
        ) &&
        live.get(attachment.id) === undefined
          ? { ...attachment, status: "failed", error: i18n.t("mobile.composer.uploadInterrupted") }
          : attachment
      )
    );
  }, [attachments, controlledAttachments, setAttachments, workspaceSendBinding]);
  /** 上传中条目的取消柄（× 移除 = XHR abort，防白传到底）。 */
  /** C07 附件上传租约（store 级） */
  const uploadCtrlsRef = useRef(
    new Map<
      string,
      {
        controller: AbortController;
        writer: typeof onAttachmentsChange;
        owner: NonNullable<PendingAttachment["zcodeOwner"]>;
        attempt: string;
      }
    >()
  );
  const uploadOwnerRef = useRef(0);
  const attachmentPickerOwnerRef = useRef<{ owner: number; picker: number } | null>(null);
  const [attachmentPicker, setAttachmentPicker] = useState(0);
  const [noCwdKey, setNoCwdKey] = useState<string | null>(null);
  const interruptedLocalUploadsRef = useRef<Array<{ id: string; attempt: string }>>([]);
  useLayoutEffect(() => {
    setNoCwdKey(null);
    const interruptedLocal = new Map(
      interruptedLocalUploadsRef.current.map(({ id, attempt }) => [id, attempt])
    );
    interruptedLocalUploadsRef.current = [];
    if (interruptedLocal.size > 0) {
      setLocalAttachments((prev) =>
        prev.map((attachment) =>
          interruptedLocal.get(attachment.id) === attachment.zcodeUploadAttempt &&
          attachment.status === "uploading"
            ? {
                ...attachment,
                status: "failed",
                error: i18n.t("mobile.composer.uploadInterrupted"),
              }
            : attachment
        )
      );
    }
    return () => {
      uploadOwnerRef.current += 1;
      const interruptedLocal: Array<{ id: string; attempt: string }> = [];
      for (const [id, upload] of uploadCtrlsRef.current) {
        upload.controller.abort();
        workspaceSendBinding?.releaseAttachmentUpload(id, upload.attempt);
        if (upload.writer) {
          upload.writer((prev) =>
            prev.map((attachment) =>
              attachment.id === id &&
              attachment.status === "uploading" &&
              attachment.zcodeUploadAttempt === upload.attempt &&
              attachment.zcodeOwner?.pairingEpoch === upload.owner.pairingEpoch &&
              attachment.zcodeOwner?.sessionId === upload.owner.sessionId &&
              attachment.zcodeOwner?.projectPath === upload.owner.projectPath
                ? {
                    ...attachment,
                    status: "failed",
                    error: i18n.t("mobile.composer.uploadInterrupted"),
                  }
                : attachment
            )
          );
        } else {
          interruptedLocal.push({ id, attempt: upload.attempt });
        }
      }
      uploadCtrlsRef.current.clear();
      interruptedLocalUploadsRef.current = interruptedLocal;
    };
  }, [sessionId, projectPath, pairingEpoch, attachmentStoreIdentity]);
  useLayoutEffect(() => {
    heldQueueSequenceRef.current += 1;
    setHeldQueuePrompt(false);
  }, [sessionId, projectPath, pairingEpoch, attachmentStoreIdentity]);
  /** 网络未知的入队请求：同草稿/同附件重试必须复用原 requestId，绝不换 ID 再登记一份。
   *  声明在核对 effect 之前：核对确认入队后要退役这一身份，后续同文同附件提交拿新 ID。 */
  const lastEnqueueRef = useRef<{
    requestId: string;
    text: string;
    paths: string[];
    draftVersion?: number;
  } | null>(null);
  /**
   * **C07**：unknown 原动作的只读核对（每挂载/每原动作只跑一次）。
   *
   * 只走 guarded GET；未命中、旧宿主、坏响应全部保持 unknown——缺席不是
   * 「未执行」的证据，绝不清稿、绝不重投。成功才按原版本/原附件结算一次；
   * 确证拒绝 / 确证零写（`send_failed`）只解锁并完整保留原稿与原批次。
   */
  const verifiedOriginalRef = useRef<string | null>(null);
  useEffect(() => {
    const pending = pendingSend;
    if (!pending || pending.pairingEpoch !== pairingEpoch || pending.phase !== "unknown") return;
    const verify = pending.zcodeVerify;
    if (!verify || verify.sessionId !== sessionId) return;
    const verifyKey = JSON.stringify([pending.pairingEpoch, pending.actionId, verify.mode]);
    if (verifiedOriginalRef.current === verifyKey) return;
    verifiedOriginalRef.current = verifyKey;
    const submitBinding = workspaceSendBinding;
    if (!submitBinding) return;
    const finishVerified = () => {
      if (!submitBinding.settle(pending.pairingEpoch, pending.actionId, "confirmed")) return;
      if (pending.draftVersion !== undefined) versionedDraft?.clear(pending.draftVersion);
      if (pending.attachmentIds.length > 0) {
        setAttachments((prev) =>
          prev.filter((attachment) => !pending.attachmentIds.includes(attachment.id))
        );
      }
      // C07：查询确认已入队 → 退役匹配的原入队身份。否则同文同附件再次显式
      // 提交时 `reusePrevious` 会复用旧 requestId（服务端按旧项幂等命中），
      // 用户以为新发了一条、实际队列不增。
      if (lastEnqueueRef.current?.requestId === pending.actionId) lastEnqueueRef.current = null;
    };
    /**
     * **确证拒绝 / 确证零写**：只解锁并保留原稿与原附件批次。
     *
     * `rejected` 是宿主显式拒绝；`send_failed` 在本账本里只在写前拒绝时落下
     * （`classify_port_error`：写帧之后的失败一律 `unknown`），两者都无需继续核对。
     * 仍按 actionId+配对代际条件结算（迟到旧 ID 不碰新动作）；入队侧不适用
     * （guarded enqueue 只有 completed 一种成功态）。
     */
    const finishRejected = () => {
      // 条件结算：只有当前工作区仍持有该原动作（同 actionId + 同配对代际）才解锁；
      // 迟到旧 ID 的结算绝不碰重挂后的新动作。
      if (!submitBinding.settle(pending.pairingEpoch, pending.actionId, "not_sent")) return;
      // 原入队身份作废：确证零写的同一 requestId 重放只会被服务端按旧登记复用，
      // 新的显式提交必须拿新 ID。
      if (lastEnqueueRef.current?.requestId === pending.actionId) lastEnqueueRef.current = null;
    };
    void (async () => {
      try {
        if (verify.mode === "send") {
          if (verify.generation === undefined) return;
          const receipt = await getGuardedZcodeAction({
            expectedHostId: verify.expectedHostId,
            sessionId: verify.sessionId,
            actionId: pending.actionId,
            generation: verify.generation,
          });
          // 只在原身份完全一致时结算；其余（含 unknown 回执）保持锁。
          if (
            receipt.actionId !== pending.actionId ||
            receipt.sessionId !== verify.sessionId ||
            receipt.generation !== verify.generation
          ) {
            return;
          }
          if (
            receipt.reasonCode === "write_unknown" ||
            receipt.reasonCode === "written_unconfirmed"
          )
            return;
          if (receipt.state === "accepted" || receipt.state === "confirmed") {
            finishVerified();
            return;
          }
          // C07：确证拒绝 / 确证零写才解锁。`send_failed` 在本账本里即「确证未写出」，
          // 但 `write_unknown` / `written_unconfirmed` 与 `unknown` 同属「可能已写出」——
          // 绝不当成零写放行重投。`noop` 不在此列（未证明零写），保持锁。
          const zeroWrite = ["stale_generation", "no_session", "payload_too_large"].includes(
            receipt.reasonCode ?? ""
          );
          if (zeroWrite && (receipt.state === "rejected" || receipt.state === "send_failed")) {
            finishRejected();
          }
          // 其余（unknown / noop / 写出未知）：确证不足，保持锁。
          return;
        }
        const receipt = await getGuardedZcodeEnqueue({
          expectedHostId: verify.expectedHostId,
          sessionId: verify.sessionId,
          requestId: pending.actionId,
        });
        if (receipt.requestId !== pending.actionId) return;
        finishVerified();
      } catch {
        // 未命中/旧宿主/坏响应：保持 unknown 与原锁；绝不回退旧路由或 POST。
      }
    })();
  }, [pendingSend, pairingEpoch, sessionId, workspaceSendBinding, versionedDraft, setAttachments]);
  /** 本次 send 提交的就绪附件 id：accepted 清的是「随本次发送」的条目，不碰续加。 */
  const submittedAttachmentIdsRef = useRef<string[] | null>(null);
  /**
   * C11：浏览器附件偏好（默认开启，按配对主机隔离）。关闭只拦新增（+ / 选择 /
   * 粘贴）；已有附件与在途上传不清理。原「?」说明移到远程设置常显。
   */
  const attachmentsEnabled = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  ).attachmentEntry;
  const canAddAttachment =
    attachmentsEnabled &&
    typeof projectPath === "string" &&
    projectPath.trim() !== "" &&
    noCwdKey !== attachmentTargetKey &&
    (controlledAttachments === null || attachmentStoreIdentity !== undefined);
  const attachInputRef = useRef<HTMLInputElement | null>(null);
  /**
   * 当前展示的待处理卡（多组并存时的切组状态）。存 id 而不是下标：宿主增删卡
   * 不会把选择挪到别的请求上；id 一旦消失则回落到首张（绝不空屏丢卡）。
   */
  const [pendingTabId, setPendingTabId] = useState<string | null>(null);

  // ==== W4：队列动作的共享在途槽与草稿事务 ====
  /** 当前在途的队列项（单写槽：与 `inFlightRef` 同源，一次只允许一个写命令）。 */
  const [queueBusyItemId, setQueueBusyItemId] = useState<string | null>(null);
  /** 「恢复运行」在途。 */
  const [queueBusyResume, setQueueBusyResume] = useState(false);
  /** 本地待发队列的入队/单条编排在途（与主按钮共用单写槽）。 */
  const [localQueueBusy, setLocalQueueBusy] = useState(false);
  const [localQueueNotice, setLocalQueueNotice] = useState<string | null>(null);
  const [localQueueError, setLocalQueueError] = useState<ZcodeErrorCode | "unknown" | null>(null);
  /**
   * 插队确认弹框：打开时**一次性绑定**队列项与目标回合（`executionId` = 打开时唯一的
   * primaryTurn）。确认只认这同一个执行 ID——绝不在确认时重新挑「当前唯一 primaryTurn」，
   * 否则 A 结束、B 开始后会把停止/发送改绑到 B。
   */
  const [priorityPrompt, setPriorityPrompt] = useState<{
    itemId: string;
    version: number;
    executionId: string;
  } | null>(null);
  const [editConflict, setEditConflict] = useState<{
    requestId: string;
    result: EditResult;
  } | null>(null);
  const [editPreflight, setEditPreflight] = useState<{
    itemId: string;
    version: number;
  } | null>(null);
  const [queueRecovery, setQueueRecovery] = useState<QueueRecoveryView | null>(null);
  /** 最近一次“再编辑”的请求 ID：新入队时带给服务端消费快照。 */
  const editedFromRef = useRef<string | null>(null);
  /** 队列动作的可见结果（撤回完成/结果不确定/失败原因）。 */
  const [queueNotice, setQueueNotice] = useState<QueueNotice | null>(null);
  /** 只有**新鲜**队列 `paused=false` 才为 true（此前绝不说「已恢复」）。 */
  const [resumeConfirmed, setResumeConfirmed] = useState(false);
  /** 剪贴板不可用时的原文兜底（只读文本框，供人工复制）。 */
  const [copyFallback, setCopyFallback] = useState<string | null>(null);
  const [copyDone, setCopyDone] = useState(false);
  const draftInputRef = useRef<HTMLTextAreaElement | null>(null);
  /** 最近一次落地的会话投影（effect 同步）：队列事务要读**最新**代际，不吃渲染闭包。 */
  const sessionRef = useRef<SessionView | null>(null);
  useEffect(() => {
    sessionRef.current = session;
  }, [session]);

  /**
   * 草稿的**唯一**写入口（计划 §5.6）：手动输入、发送后清空、切会话共用，
   * 保证 `draftRef.current` 与 state 永远同值，消除两处各写一半的竞态。
   */
  const updateDraft = useCallback((text: string) => {
    if (draftRef.current !== text) draftRevisionRef.current += 1;
    draftRef.current = text;
    setDraftRef.current(text);
  }, []);

  // 「已恢复」只对**本次**恢复有效：队列再次被暂停（回合停止/出错）→ 立即收回这句话，
  // 免得「已暂停」和「已恢复」并排出现。
  useEffect(() => {
    if (session?.queue?.paused === true) setResumeConfirmed(false);
  }, [session?.queue?.paused]);

  // 仅 send 的 accepted 允许清本次草稿（hook 语义）；失败/拒绝/未知一律保留。
  // 迟到回执竞态：accepted 到达时若草稿已被续写成别的内容，那是**新**输入，必须保留——
  // 只有草稿仍等于本次提交原文才清空（连点两次发送的场景由 hook 复位标记兜底）。
  useEffect(() => {
    if (!draftCleared || workspaceSendBinding) return;
    const submitted = submittedDraftRef.current;
    // 竞态守卫：草稿被续写 → 那是新输入，草稿保留。
    const unchanged = !hasVersionedDraft && submitted !== null && draftRef.current === submitted;
    if (unchanged) {
      updateDraft("");
    }
    // 三轮评审 P2-2：附件清理**独立于草稿**——已上传并引用进已发送正文的附件属
    // 本次提交，accepted 即按提交批次 id 清除（续加的新附件保留）；文字才按是否
    // 续写决定去留。否则续写期间 accepted 会把旧附件留到下一次发送重复携带。
    const sentIds = submittedAttachmentIdsRef.current;
    if (sentIds !== null) {
      submittedAttachmentIdsRef.current = null;
      setAttachments((prev) => prev.filter((a) => !sentIds.includes(a.id)));
    }
  }, [draftCleared, updateDraft, hasVersionedDraft]);

  /** choice 选择器打开时默认焦点在「保留旧队列」（破坏性选项绝不默认聚焦）。 */
  useEffect(() => {
    if (heldQueuePrompt) heldQueueKeepRef.current?.focus();
  }, [heldQueuePrompt]);

  // 换会话清旧回执与旧草稿：上一次会话的受理状态不得贴到新会话。
  // T05：受控草稿在挂载时可能带着会话工作区恢复的内容——首次挂载不是「换会话」，
  // 不得清稿（旧实现只清内部空 state，清一次无害；受控后清掉就是丢恢复）。
  const previousSessionIdRef = useRef(sessionId);
  useEffect(() => {
    const changed = previousSessionIdRef.current !== sessionId;
    previousSessionIdRef.current = sessionId;
    if (changed) {
      setReceipt(null);
      updateDraft("");
      submittedDraftRef.current = null;
      // 切会话：旧会话的 choice 选择器不得留下（期望 IDs 属于旧队列）。
      setHeldQueuePrompt(false);
      setHeldQueueChanged(false);
      // W4：队列动作的在途标识/结果/恢复确认/冲突对话/剪贴板兜底都不跨会话。
      setQueueBusyItemId(null);
      setQueueBusyResume(false);
      setQueueNotice(null);
      setResumeConfirmed(false);
      setLocalQueueBusy(false);
      setLocalQueueNotice(null);
      setLocalQueueError(null);
      setPriorityPrompt(null);
      setEditConflict(null);
      setEditPreflight(null);
      setQueueRecovery(null);
      editedFromRef.current = null;
      setCopyFallback(null);
      setCopyDone(false);
      // 三轮 C：附件与在途上传不跨会话残留。C07：受控批次归会话工作区、按
      // workspaceKey 天然隔离——此处不得清空，否则会把新会话已恢复的批次抹掉。
      if (controlledAttachments === null) setLocalAttachments([]);
      submittedAttachmentIdsRef.current = null;
      // 切组选择不跨会话残留（旧会话的 interaction id 在新会话没有意义）。
      setPendingTabId(null);
      setPendingProvider(null);
      setPendingModel(null);
      // 抢回面同样不跨会话残留（T8）。
      setTakeoverBusy(false);
      setTakeoverStillConflict(false);
      setTakeoverError(null);
      takeoverInFlightRef.current = false;
    }
  }, [sessionId, updateDraft]);

  // A5 基线「打开官方页面」的显式辅助入口：只读已保存链接（不自动打开、不代理点击）。
  useEffect(() => {
    let alive = true;
    setOfficialUrl(null);
    void fetchZcodeControl().then((availability) => {
      if (alive) setOfficialUrl(availability.url);
    });
    return () => {
      alive = false;
    };
  }, [sessionId]);

  // ==== T8 冲突态「断开并抢回」 ====
  /** 抢回 POST 在途（busy 态 + 同帧双击闸）。 */
  const [takeoverBusy, setTakeoverBusy] = useState(false);
  /** 服务端一次抢回后仍 conflict：只提示先关官方页面，绝不二次请求。 */
  const [takeoverStillConflict, setTakeoverStillConflict] = useState(false);
  /** 抢回失败的冻结原因码（文案按码本地化，码只进 data-reason-code）。 */
  const [takeoverError, setTakeoverError] = useState<ZcodeErrorCode | "unknown" | null>(null);
  const takeoverInFlightRef = useRef(false);

  /** 一次抢回一个在途槽：busy 期间重入一律丢弃（绝不产生第二次 POST）。 */
  const handleTakeover = () => {
    if (takeoverInFlightRef.current) return;
    takeoverInFlightRef.current = true;
    setTakeoverBusy(true);
    setTakeoverStillConflict(false);
    setTakeoverError(null);
    void postZcodeTakeover()
      .then((view) => {
        // 仍 conflict（官方页还在线）：服务端已按契约只试一次，这里只提示。
        setTakeoverStillConflict(view.state === "conflict");
        // 成功（含仍 conflict）后重拉权威连接/会话视图（现有 GET 纠偏机制）。
        void refresh();
      })
      .catch((error: unknown) => {
        // 失败显示冻结码原因：网络层（status=null）按 offline 口径，其余按服务端码。
        setTakeoverError(
          error instanceof ZcodeControlApiError
            ? (error.code ?? (error.status === null ? "offline" : "unknown"))
            : "unknown"
        );
      })
      .finally(() => {
        takeoverInFlightRef.current = false;
        setTakeoverBusy(false);
      });
  };

  const openOfficial = () => {
    if (officialUrl === null) return;
    window.open(officialUrl, "_blank", "noopener,noreferrer");
  };

  // 写面硬门：连接已配对 + 会话就绪（陈旧投影 ready=false 一律零写）。
  const gateReason = actionGateReason(connection, session);
  // 发送区原因优先取 hook 的如实连接/回执原因；连接正常但投影未就绪时显示 not_ready。
  const displayReason = reason ?? gateReason;

  /**
   * 待处理卡的展示组：默认第一张；用户切过的 id 若仍在册就继续用，被宿主撤掉则回落
   * 首张——其余卡一直挂载（视觉隐藏），所以切组不会丢任何草稿，也绝不丢请求。
   */
  const pendings = session?.pending ?? [];
  const activePendingId =
    pendings.find((pending) => pending.interactionId === pendingTabId)?.interactionId ??
    pendings[0]?.interactionId ??
    null;

  const activePending = pendings.find((pending) => pending.interactionId === activePendingId);
  const questionSheetKey =
    session !== null && activePending?.kind === "userInput" && !isPendingPlanApproval(activePending)
      ? `${sessionId}:${session.generation}:${activePending.interactionId}`
      : null;

  /**
   * 统一写入口（计划 §5.6）：返回**typed 回执**，供队列事务 `await` 判断命运。
   * 单在途槽仍是 `inFlightRef`——第二次调用直接抛（绝不产生第二个 actionId）；
   * 回执落地与清零原因面的语义与原 `runOnce` 完全一致（既有主按钮行为不变）。
   */
  const runAction = useCallback(
    async (
      action: ControlAction,
      options?: {
        awaitReadback?: boolean;
        onPrepared?: (action: ControlAction) => void;
        actionId?: string;
        expectedHostId?: string;
        deadlineAt?: number;
      }
    ): Promise<ActionReceipt> => {
      if (inFlightRef.current) throw new Error("zcode_action_busy");
      inFlightRef.current = true;
      // 新提交开始即清旧回执（C2）：上一次的「已受理」绝不得贴到在途/失败/未知的
      // 新动作上——accepted 越级正是本面板要防的失真。
      setReceipt(null);
      try {
        // C08：会话选项 Sheet 的写成功后 owner 保留到有序回读落地；其余入口
        // （模式快捷键/发送/队列）保持原即时释放语义。
        const next = await submit(action, {
          awaitReadback: options?.awaitReadback === true,
          onPrepared: options?.onPrepared,
          actionId: options?.actionId,
          deadlineAt: options?.deadlineAt,
        });
        setReceipt(next);
        return next;
      } finally {
        inFlightRef.current = false;
      }
    },
    [submit]
  );

  /** 一次动作一个在途槽：同帧重入直接丢弃，回执只认第一次提交。 */
  const runOnce = (action: ControlAction) => {
    if (inFlightRef.current) return;
    void runAction(action).catch(() => {
      // 传输层失败：hook 已置冻结原因码；草稿保留，绝不自动重发。
    });
  };

  // ==== R5/U3：发送／打断共用主按钮 ====
  // 打断目标：只认新鲜 control 里唯一的 primaryTurn（多目标拒绝，禁止随取第一个）；
  // 只发 stop，绝不夹带 sendText。
  const stopTargets = (session?.control?.activeWorks ?? []).filter(
    (work) => work.kind === "primaryTurn" && work.foregroundExecutionId !== null
  );
  const stopTarget = stopTargets.length === 1 ? stopTargets[0].foregroundExecutionId : null;
  /** 官方新鲜 control 判定「运行中」（不看看板颜色、不猜本地忙态）。 */
  const running = stopTargets.length > 0;
  /**
   * T13-Z / D23：本地待发「插队」入口的宿主证据门，与服务端
   * `prioritize_inner` 的 fresh preflight 同口径：
   * - 投影未就绪 / control 缺失 → 无法判定当前回合（unsupported）；
   * - pending 非空（问题/审批）→ 不是可普通发送的空档（unsupported）；
   * - send 能力未开闸 → 直接发送与「终止后发送」都不可行（unsupported）；
   * - 空闲（无 activeWorks）→ 只提前发送所选项（send 路径）；
   * - 有活动工作 → 必须恰好 1 个 primaryTurn、stop 目标唯一、interrupt 已开闸，
   *   才允许「终止当前回合后只发所选项」（interrupt 路径）；其余 unsupported。
   * 这里只做入口门；服务端 `prioritize` 仍会用新鲜视图复核同一组能力。
   */
  const activeWorkCount = session?.control?.activeWorks.length ?? 0;
  const localQueueJumpBlocked: "control" | "pending" | "send" | "target" | "interrupt" | null =
    session === null || !session.ready || session.control === null
      ? "control"
      : session.pending.length > 0
        ? "pending"
        : !session.capabilities.send.enabled
          ? "send"
          : activeWorkCount === 0
            ? null
            : activeWorkCount === 1 && stopTarget !== null && session.capabilities.interrupt.enabled
              ? null
              : activeWorkCount > 1 || stopTarget === null
                ? "target"
                : "interrupt";
  const localQueueJumpPath: ZcodeLocalQueueJumpPath =
    localQueueJumpBlocked !== null ? "unsupported" : activeWorkCount === 0 ? "send" : "interrupt";
  const localQueueJumpBlockedReason =
    localQueueJumpBlocked === "control"
      ? i18n.t("mobile.zcodeControl.localQueueJumpControlUnavailable")
      : localQueueJumpBlocked === "pending"
        ? i18n.t("mobile.zcodeControl.localQueueJumpPending")
        : localQueueJumpBlocked === "send"
          ? i18n.t("mobile.zcodeControl.localQueueJumpSendUnavailable")
          : localQueueJumpBlocked === "target"
            ? i18n.t("mobile.zcodeControl.localQueueJumpTargetAmbiguous")
            : localQueueJumpBlocked === "interrupt"
              ? i18n.t("mobile.zcodeControl.localQueueJumpInterruptUnavailable")
              : null;
  const localQueueJumpErrorCode: ZcodeErrorCode =
    localQueueJumpBlocked === "target"
      ? "target_ambiguous"
      : localQueueJumpBlocked === "control" || localQueueJumpBlocked === "pending"
        ? "not_ready"
        : "needs_evidence";
  /** 运行时/本地已有待发/队列暂停：普通发送先进入 Tuvis 待发，不直接抢上游。 */
  const sendUsesOutbox =
    running ||
    localQueue?.autoDrain === false ||
    (localQueue?.items.some((item) => item.state === "queued") ?? false);
  const outboxRef = useRef(sendUsesOutbox);
  const draftVersionRef = useRef(draftVersion);
  useLayoutEffect(() => {
    outboxRef.current = sendUsesOutbox;
    draftVersionRef.current = draftVersion;
  }, [sendUsesOutbox, draftVersion]);
  /**
   * 附件闸：上传中/失败条目在列 → 此刻不可发送（沿用既有提示阻止发送）。附件在途
   * 时主按钮**留在发送位**、绝不翻成打断（用户正在组装消息，不能被静默换成打断）。
   */
  const attachmentBlocked = attachments.some(
    (a) => a.status === "uploading" || a.status === "failed"
  );
  /**
   * 有内容在手：文字非空**或**存在**就绪**附件（就绪 = 上传完成、可随正文上行）。
   * 上传中/失败附件不算可发内容——它们只把发送位锁住并挂既有提示。
   */
  const hasContent = draft.trim().length > 0 || attachments.some((a) => a.status === "ready");
  /**
   * 旧代际：会话投影代际落后于连接代际 → 写面零写（与服务端 stale_generation 同口径：
   * 旧代际的 stop 目标必然失效、服务端也必然拒收）。只关主按钮，逐题卡语义不变（R3）。
   */
  const staleGeneration =
    connection !== null && session !== null && session.generation < connection.generation;
  /** 发送闸：写面硬门 + send 能力 + 附件闸 + 代际新鲜度。 */
  const sendAllowed =
    gateReason === null &&
    session !== null &&
    session.capabilities.send.enabled &&
    !attachmentBlocked &&
    !unboundUnknownTargets.has(attachmentTargetKey) &&
    !(pendingSend && pendingSend.pairingEpoch === pairingEpoch) &&
    !staleGeneration;
  /** 打断闸：写面硬门 + interrupt 能力 + 唯一 stop 目标（既有守卫原值）+ 代际新鲜度。 */
  const stopAllowed =
    gateReason === null &&
    session !== null &&
    session.capabilities.interrupt.enabled &&
    stopTarget !== null &&
    !attachmentBlocked &&
    !staleGeneration;
  /** 在途（任一动作 POST 未回，**含队列动作**）→ 主按钮禁用：零第二个动作。 */
  const busy = submitting || queueBusyItemId !== null || queueBusyResume || localQueueBusy;
  /** 主按钮唯一动作（纯函数推导，见 zcode-primary-action.ts）。 */
  const primaryAction = deriveZcodePrimaryAction({
    hasContent,
    running,
    sendAllowed,
    stopAllowed,
    busy,
  });
  /**
   * 打断位：运行中 + 手上无可发内容 + 附件闸未闭 → 按钮代表「打断当前回合」。
   * 有内容（含就绪附件）时按钮留在发送位：有内容发送绝不先打断。
   */
  // 运行中且无内容 = 用户以为要打断的位；但最终文案只在真的可执行 stop 时显示
  // 「打断」，能力关闭/多目标歧义/守卫缺失时回落「发送」（禁用态），不能给不可执行
  // 的承诺。stop 在途时 primaryAction 已 disabled，但语义位仍是打断——保留「打断」
  // 文案，避免在停止请求飞出去的一瞬翻成“发送”。
  const stopIntent = running && !hasContent && !attachmentBlocked;
  const stopSlot = primaryAction === "stop" || (busy && stopIntent && stopAllowed);
  /**
   * 主按钮旁的原因（冻结码）：删除独立打断行后，原因必须仍在按钮旁可见。
   * 优先级：写面硬门 > 旧代际 > 打断位（能力关闭 / 目标歧义）> 发送位（能力关闭）。
   * 附件闸另有既有提示（zcode-attach-notice）说明原因，这里不重复冻结码。
   */
  const primaryReason: string | null =
    primaryAction !== "disabled"
      ? null
      : (gateReason ??
        (staleGeneration
          ? "stale_generation"
          : stopIntent
            ? session !== null && !session.capabilities.interrupt.enabled
              ? (session.capabilities.interrupt.reasonCode ?? "unknown")
              : stopTarget === null
                ? "target_ambiguous"
                : null
            : session !== null && !session.capabilities.send.enabled
              ? (session.capabilities.send.reasonCode ?? "not_ready")
              : null));

  /**
   * T11：主位共享组件的动作视图。**不改变** ZCode 既有的 send/stop 决策
   * （主位在 T13-Z 保持运行中空框=终止、非空=入队；本地队列插队的宿主证据门
   * 由 `localQueueJumpPath` 单独负责）：
   * - send/stop 可用态直接映射；
   * - disabled 时保留既有语义位：运行空框且终止不可执行 → 回落「发送」禁用位
   *   （不给不可执行的终止承诺）；终止在途（busy + stopIntent + stopAllowed）→
   *   保持「打断」语义位但禁用（防双发）。
   */
  const primaryView: PrimaryActionResult =
    primaryAction === "send"
      ? { kind: "send", enabled: true }
      : primaryAction === "stop"
        ? { kind: "stop", enabled: true }
        : {
            kind: stopSlot ? "stop" : "send",
            enabled: false,
            reason: stopSlot ? "stop_unavailable" : "send_unavailable",
          };

  /** T06 修复：ZCode 写面的**已证实**失败/结果未知 → 工作区注意力。
   *  能力/连接档位（not_ready 等）尚未逐码分类，暂不冒充「需要处理」——工作区仍
   *  保留中性的「进入对话」入口；该分类登记为 T11 依赖（见 task-6 修复报告）。 */
  const zcodeAttention =
    reason !== null || queueNotice?.state === "error" || queueNotice?.state === "uncertain";
  useEffect(() => {
    onAttentionChange?.(zcodeAttention);
  }, [zcodeAttention, onAttentionChange]);

  /**
   * 附件闸提示（既有提示，R5 保留）：上传中/失败条目在列 → 提示「等上传完成再发送」
   * /「先移除失败附件」。**派生自附件状态**（不再是点击后的瞬时提示）：主按钮此时
   * 已禁用，用户必须先看到原因才知道为什么点不动。
   */
  const attachNotice: "uploading" | "failed" | null = attachments.some(
    (a) => a.status === "uploading"
  )
    ? "uploading"
    : attachments.some((a) => a.status === "failed")
      ? "failed"
      : null;

  // 三轮 C：附件上传（通用通道；状态机与 MessageComposer 同形，无速率估算）。
  const addZcodeFiles = (files: File[]) => {
    // C11：偏好关闭 = 所有入口（+ / 选择 / 粘贴）一律不新增；已有批次不动。
    if (!canAddAttachment) return;
    const uploadOwner = uploadOwnerRef.current;
    const pairingEpoch = currentPairingEpoch();
    const uploadIsCurrent = () =>
      uploadOwnerRef.current === uploadOwner && isPairingEpochCurrent(pairingEpoch);
    for (const file of files) {
      if (!uploadIsCurrent()) return;
      const id = newAttachmentId();
      const attempt = newActionId();
      const isImage = isImageFile(file);
      const owner = { pairingEpoch, sessionId, projectPath: projectPath ?? "" };
      setAttachments((prev) => [
        ...prev,
        {
          id,
          name: file.name || (isImage ? file.name : "file"),
          isImage,
          status: "uploading",
          zcodeOwner: owner,
          zcodeUploadAttempt: attempt,
        },
      ]);
      const ctrl = new AbortController();
      uploadCtrlsRef.current.set(id, {
        controller: ctrl,
        writer: controlledAttachments?.set,
        owner,
        attempt,
      });
      // C07：store 级不可复用租约——只有真实登记的上传才是「活上传」；并存的
      // 另一面板挂载扫描不得把这里仍在进行的条目标失败。
      if (workspaceSendBinding) {
        if (!workspaceSendBinding.beginAttachmentUpload(id, attempt)) {
          uploadCtrlsRef.current.delete(id);
          setAttachments((prev) =>
            prev.filter((a) => a.id !== id || a.zcodeUploadAttempt !== attempt)
          );
          continue;
        }
      }
      /** C07：回执必须同时命中 store 级租约——外部替换条目时即使复制了同一
       *  attempt 字符串，也不能让旧 XHR 覆盖新条目（租约不可复用）。 */
      const ownsUpload = () => workspaceSendBinding?.ownsAttachmentUpload(id, attempt) ?? true;
      void uploadAttachment(sessionId, file, ctrl.signal, (loaded, total) => {
        if (!uploadIsCurrent() || !ownsUpload()) return;
        setAttachments((prev) =>
          prev.map((a) =>
            a.id === id && a.zcodeUploadAttempt === attempt && a.status === "uploading"
              ? { ...a, loaded, total: total > 0 ? total : null }
              : a
          )
        );
      })
        .then((res) => {
          if (!uploadIsCurrent()) return;
          if (res === null) throw new ApiError(403, i18n.t("mobile.zcodeControl.deviceInvalid"));
          if (typeof res.path !== "string" || res.path.trim() === "")
            throw new Error(i18n.t("mobile.composer.uploadInterrupted"));
          if (!ownsUpload()) return;
          setAttachments((prev) =>
            prev.map((a) =>
              a.id === id && a.zcodeUploadAttempt === attempt && a.status === "uploading"
                ? { ...a, status: "ready", path: res.path }
                : a
            )
          );
        })
        .catch((e: unknown) => {
          if (!uploadIsCurrent() || !ownsUpload()) return;
          if (ctrl.signal.aborted) {
            // 用户取消：chip 已随 removeZcodeAttachment 移除，静默收尾。
            setAttachments((prev) =>
              prev.filter((a) => a.id !== id || a.zcodeUploadAttempt !== attempt)
            );
            return;
          }
          if (!ownsUpload()) return;
          const isNoCwd = e instanceof ApiError && e.status === 404 && e.message === "no_cwd";
          if (isNoCwd) setNoCwdKey(attachmentTargetKey);
          const reason = isNoCwd
            ? i18n.t("mobile.composer.noCwdShort")
            : e instanceof ApiError
              ? e.message
              : e instanceof Error
                ? e.message
                : String(e);
          setAttachments((prev) =>
            prev.map((a) =>
              a.id === id && a.zcodeUploadAttempt === attempt && a.status === "uploading"
                ? { ...a, status: "failed", error: reason }
                : a
            )
          );
        })
        .finally(() => {
          workspaceSendBinding?.releaseAttachmentUpload(id, attempt);
          if (uploadCtrlsRef.current.get(id)?.controller === ctrl)
            uploadCtrlsRef.current.delete(id);
        });
    }
  };

  const removeZcodeAttachment = (id: string) => {
    // 上传中移除 = 取消（XHR abort），与 MessageComposer 同语义。
    // C07：撤销的只是**这一条目的这一次**上传尝试——先断开 store 级租约（迟到
    // 回执不再拥有该条目），再 abort 并删 chip。其他条目/其他面板的租约不动。
    const upload = uploadCtrlsRef.current.get(id);
    if (upload) {
      workspaceSendBinding?.releaseAttachmentUpload(id, upload.attempt);
      upload.controller.abort();
      uploadCtrlsRef.current.delete(id);
    } else {
      // 重挂残留或已无句柄：仍按当前条目记录的 attempt 释放，避免旧租约悬挂。
      const entry = attachmentsRef.current.find((attachment) => attachment.id === id);
      if (entry?.zcodeUploadAttempt !== undefined) {
        workspaceSendBinding?.releaseAttachmentUpload(id, entry.zcodeUploadAttempt);
      }
    }
    setAttachments((prev) => prev.filter((a) => a.id !== id));
  };

  /** 粘贴图片走同一上传链路；非图片放行默认文本行为。 */
  const handleZcodePaste = (e: ReactClipboardEvent<HTMLTextAreaElement>) => {
    if (!canAddAttachment) return;
    const images = Array.from(e.clipboardData?.files ?? []).filter((f) => isImageFile(f));
    if (images.length === 0) return;
    e.preventDefault();
    addZcodeFiles(images);
  };

  /** 真正提交发送（一次一个 actionId）；`heldQueue` 只在用户确认处置后携带。 */
  const submitSend = (heldQueue?: HeldQueueChoice) => {
    if (
      !sendAllowed ||
      session === null ||
      inFlightRef.current ||
      JSON.stringify([currentPairingEpoch(), sessionId, projectPath]) !== attachmentTargetKey
    )
      return;
    const current = attachmentsRef.current.filter(belongsToTarget);
    const markup = attachmentMarkup(
      current.filter((a) => typeof a.path === "string" && a.path.trim() !== "")
    );
    const text = draft.trim();
    if (text.length === 0 && markup.length === 0) {
      setHeldQueuePrompt(false);
      return;
    }
    // 记下本次提交原文与随行附件：accepted 清「同一份」，失败/未知全保留。
    submittedDraftRef.current = draft;
    const submittedVersion = versionedDraft?.version;
    const pairingEpoch = currentPairingEpoch();
    const sendOwner = uploadOwnerRef.current;
    const sendSequence = heldQueueSequenceRef.current;
    const sendSnapshot = heldQueueSnapshotRef.current;
    const submittedIds = current
      .filter((a) => a.status === "ready" && typeof a.path === "string" && a.path.trim() !== "")
      .map((a) => a.id);
    const actionId = newActionId();
    const payload = markup ? (text ? `${draft}\n${markup}` : markup) : draft;
    if (workspaceSendBinding) {
      if (
        submittedVersion === undefined ||
        !workspaceSendBinding.begin({
          actionId,
          pairingEpoch,
          phase: "in_flight",
          payload,
          ...(expectedHostId
            ? {
                zcodeVerify: {
                  expectedHostId,
                  sessionId,
                  generation: session.generation,
                  mode: "send" as const,
                },
              }
            : {}),
          draftVersion: submittedVersion,
          attachmentIds: submittedIds,
          createdAt: Date.now(),
        })
      )
        return;
    }
    submittedAttachmentIdsRef.current = submittedIds;
    setHeldQueuePrompt(false);
    setHeldQueueChanged(false);
    const action: ControlAction = {
      kind: "send",
      sessionId,
      generation: session.generation,
      text: payload, // 多行原样上行
      ...(heldQueue ? { heldQueue } : {}),
    };
    void runAction(action, { actionId })
      .then((next) => {
        if (workspaceSendBinding) {
          if (next.state === "accepted")
            workspaceSendBinding.settle(pairingEpoch, actionId, "confirmed");
          else if (next.state === "rejected" || next.state === "send_failed")
            workspaceSendBinding.settle(pairingEpoch, actionId, "not_sent");
          else workspaceSendBinding.markUnknown(pairingEpoch, actionId);
          return;
        }
        if (
          aliveRef.current &&
          uploadOwnerRef.current === sendOwner &&
          isPairingEpochCurrent(pairingEpoch) &&
          next.state !== "accepted" &&
          next.state !== "rejected" &&
          next.state !== "send_failed"
        ) {
          setUnboundUnknownTargets((prev) => new Set(prev).add(attachmentTargetKey));
        }
        // 直接调用提交时捕获的 App 工作区回调：组件卸载不影响原 key 的版本门，
        // A→B→A 同文本、重复/旧回执都由 store 的 draftVersion 拒绝。
        if (next.state === "accepted" && isPairingEpochCurrent(pairingEpoch)) {
          if (submittedVersion !== undefined) versionedDraft?.clear(submittedVersion);
          setAttachments((prev) =>
            prev.filter((attachment) => !submittedIds.includes(attachment.id))
          );
        }
      })
      .catch((error: unknown) => {
        if (
          (error instanceof Error && error.message === "zcode_action_busy") ||
          isKnownPreDispatchError(error, "send")
        ) {
          workspaceSendBinding?.settle(pairingEpoch, actionId, "not_sent");
        } else {
          if (workspaceSendBinding) workspaceSendBinding.markUnknown(pairingEpoch, actionId);
          else if (
            aliveRef.current &&
            uploadOwnerRef.current === sendOwner &&
            isPairingEpochCurrent(pairingEpoch)
          )
            setUnboundUnknownTargets((prev) => new Set(prev).add(attachmentTargetKey));
        }
        if (
          heldQueue === undefined ||
          !(error instanceof ZcodeControlApiError) ||
          error.code !== "invalid_action"
        ) {
          return;
        }
        // `invalid_action` 可能是 heldQueue CAS 失配。重拉后仅当同代、已知队列的 ID
        // 集合/顺序真的变化时才重新询问；不重试发送，也不复用旧期望值。
        void (async () => {
          try {
            const fresh = await refresh();
            if (
              !aliveRef.current ||
              uploadOwnerRef.current !== sendOwner ||
              heldQueueSequenceRef.current !== sendSequence ||
              sendSnapshot === null ||
              draftRef.current !== sendSnapshot.draft ||
              draftRevisionRef.current !== sendSnapshot.draftRevision ||
              draftVersionRef.current !== sendSnapshot.draftVersion ||
              attachmentStamp() !== sendSnapshot.attachments ||
              outboxRef.current ||
              !isPairingEpochCurrent(pairingEpoch) ||
              fresh === null ||
              fresh.sessionId !== sessionId ||
              fresh.generation !== action.generation ||
              !fresh.ready ||
              fresh.queue?.known !== true
            ) {
              return;
            }
            const currentIds = fresh.queue.items.map((item) => item.inputId);
            const expectedIds = heldQueue.expectedQueueItemIds;
            const unchanged =
              currentIds.length === expectedIds.length &&
              currentIds.every((id, index) => id === expectedIds[index]);
            if (unchanged) return;
            setHeldQueueChanged(true);
            if (fresh.inputRouting?.mode === "choice" && currentIds.length > 0) {
              heldQueueOwnerRef.current = sendOwner;
              heldQueueSnapshotRef.current = {
                ...sendSnapshot,
                queue: JSON.stringify(currentIds),
                routing: "choice",
              };
              setHeldQueuePrompt(true);
            }
          } catch {
            // GET 失败时保留 hook 的真实错误原因；绝不按旧队列自动重发。
          }
        })();
      });
  };

  /**
   * 忙态入队（Q6）：只创建 Tuvis 待发项，绝不直接 POST `/zcode/actions send`。
   * 成功回执不等于宿主受理；清的是**本次提交**的草稿/附件，续写的新内容保留。
   */
  const submitEnqueue = () => {
    if (
      !sendAllowed ||
      session === null ||
      inFlightRef.current ||
      JSON.stringify([currentPairingEpoch(), sessionId, projectPath]) !== attachmentTargetKey
    )
      return;
    const current = attachmentsRef.current.filter(belongsToTarget);
    const ready = current.filter(
      (a) => a.status === "ready" && typeof a.path === "string" && a.path.trim() !== ""
    );
    if (draft.trim().length === 0 && ready.length === 0) return;
    const submittedText = draft;
    const pairingEpoch = currentPairingEpoch();
    const sendOwner = uploadOwnerRef.current;
    const submittedIds = ready.map((a) => a.id);
    const submittedPaths = ready.map((a) => a.path as string);
    const previous = lastEnqueueRef.current;
    const reusePrevious =
      previous !== null &&
      previous.text === submittedText &&
      previous.paths.length === submittedPaths.length &&
      previous.paths.every((path, index) => path === submittedPaths[index]);
    const requestId = reusePrevious ? previous.requestId : newActionId();
    const submittedVersion = reusePrevious ? previous.draftVersion : versionedDraft?.version;
    lastEnqueueRef.current = {
      requestId,
      text: submittedText,
      paths: submittedPaths,
      draftVersion: submittedVersion,
    };
    const editedFrom = editedFromRef.current;
    const queueRequest = {
      sessionId,
      projectPath,
      draft: {
        text: draft,
        attachments: ready.map((a) => ({
          name: a.name,
          path: a.path as string,
          isImage: a.isImage,
        })),
      },
      ...(editedFrom === null ? {} : { editedFrom }),
    };
    if (
      workspaceSendBinding &&
      (submittedVersion === undefined ||
        !workspaceSendBinding.begin({
          actionId: requestId,
          pairingEpoch,
          phase: "in_flight",
          payload: JSON.stringify(queueRequest),
          zcodeQueue: queueRequest,
          ...(expectedHostId
            ? { zcodeVerify: { expectedHostId, sessionId, mode: "enqueue" as const } }
            : {}),
          draftVersion: submittedVersion,
          attachmentIds: submittedIds,
          createdAt: Date.now(),
        }))
    )
      return;
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    void enqueueZcodeMessage({
      requestId,
      sessionId: queueRequest.sessionId,
      draft: queueRequest.draft,
      ...(queueRequest.editedFrom === undefined ? {} : { editedFrom: queueRequest.editedFrom }),
    })
      .then(async (receipt) => {
        if (
          !receipt ||
          typeof receipt !== "object" ||
          typeof receipt.itemId !== "string" ||
          receipt.itemId.trim() === "" ||
          !Number.isSafeInteger(receipt.itemVersion) ||
          receipt.itemVersion < 1 ||
          !Number.isSafeInteger(receipt.queueVersion) ||
          receipt.queueVersion < 1 ||
          !Number.isSafeInteger(receipt.position) ||
          receipt.position < 1 ||
          receipt.position > 0xffff_ffff
        ) {
          throw new Error("unverified_enqueue_receipt");
        }
        if (!isPairingEpochCurrent(pairingEpoch)) return;
        if (workspaceSendBinding) {
          if (!workspaceSendBinding.settle(pairingEpoch, requestId, "confirmed")) return;
        } else {
          if (submittedVersion !== undefined) versionedDraft?.clear(submittedVersion);
          setAttachments((prev) => prev.filter((a) => !submittedIds.includes(a.id)));
        }
        editedFromRef.current = null;
        if (!aliveRef.current) return;
        await refreshLocalQueue();
        if (!aliveRef.current) return;
        if (!hasVersionedDraft && draftRef.current === submittedText) {
          updateDraft("");
        }
        lastEnqueueRef.current = null;
        setLocalQueueNotice("added");
      })
      .catch((error: unknown) => {
        // 4xx 是确定拒绝（换 ID 才可能成功）；网络/5xx 保留 ID，用户重试时幂等复用。
        if (isKnownPreDispatchError(error, "enqueue")) {
          lastEnqueueRef.current = null;
          workspaceSendBinding?.settle(pairingEpoch, requestId, "not_sent");
        } else {
          if (workspaceSendBinding) workspaceSendBinding.markUnknown(pairingEpoch, requestId);
          else if (
            aliveRef.current &&
            uploadOwnerRef.current === sendOwner &&
            isPairingEpochCurrent(pairingEpoch)
          )
            setUnboundUnknownTargets((prev) => new Set(prev).add(attachmentTargetKey));
        }
        if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (aliveRef.current) setLocalQueueBusy(false);
      });
  };

  function heldQueueSnapshot(view: SessionView) {
    return {
      draft: draftRef.current,
      draftRevision: draftRevisionRef.current,
      draftVersion: versionedDraft?.version,
      attachments: attachmentStamp(),
      queue: JSON.stringify((view.queue?.items ?? []).map((item) => item.inputId)),
      generation: view.generation,
      routing: view.inputRouting?.mode,
      outbox: sendUsesOutbox,
    };
  }

  const handleSend = () => {
    if (primaryAction !== "send") return;
    if (!sendAllowed || session === null || inFlightRef.current) return;
    heldQueueSequenceRef.current += 1;
    const current = attachmentsRef.current;
    const markup = attachmentMarkup(
      current.filter((a) => typeof a.path === "string" && a.path.trim() !== "")
    );
    const text = draft.trim();
    // 空正文绝不 POST（按钮是控制通道占位，不是「发空消息」的许可）。
    if (text.length === 0 && markup.length === 0) return;
    // 运行中/已有待发：先入队，绝不越过本地队列直接发上游。
    if (sendUsesOutbox) {
      submitEnqueue();
      return;
    }
    // 官方 `choice` + 非空队列：先让用户显式决定旧队列的处置（保留/清空/取消）。
    // 取消不发；确认后**一次** send（新 actionId）。UI 绝不默认清空。
    if (session.inputRouting?.mode === "choice" && (session.queue?.items.length ?? 0) > 0) {
      setHeldQueueChanged(false);
      heldQueueOwnerRef.current = uploadOwnerRef.current;
      heldQueueSnapshotRef.current = heldQueueSnapshot(session);
      setHeldQueuePrompt(true);
      return;
    }
    submitSend();
  };

  /** 用户确认旧队列处置：CAS 期望值取当前手机可见队列的完整 ID（服务端再核对）。 */
  const confirmHeldQueue = (disposition: HeldQueueDisposition) => {
    if (
      session === null ||
      heldQueueOwnerRef.current !== uploadOwnerRef.current ||
      !isPairingEpochCurrent(pairingEpoch)
    ) {
      setHeldQueuePrompt(false);
      setHeldQueueChanged(false);
      return;
    }
    const expected = heldQueueSnapshotRef.current;
    const current = heldQueueSnapshot(session);
    if (
      expected === null ||
      expected.draft !== current.draft ||
      expected.draftRevision !== current.draftRevision ||
      expected.draftVersion !== current.draftVersion ||
      expected.attachments !== current.attachments ||
      expected.queue !== current.queue ||
      expected.generation !== current.generation ||
      expected.routing !== "choice" ||
      current.routing !== "choice" ||
      current.outbox
    ) {
      setHeldQueuePrompt(false);
      setHeldQueueChanged(expected !== null && expected.queue !== current.queue);
      return;
    }
    const expectedQueueItemIds = (session.queue?.items ?? []).map((item) => item.inputId);
    submitSend({
      disposition,
      expectedQueueItemIds,
    });
  };

  const handleInterrupt = () => {
    if (primaryAction !== "stop") return;
    if (session === null || stopTarget === null || inFlightRef.current) return;
    runOnce({
      kind: "stop",
      sessionId,
      generation: session.generation,
      expectedForegroundExecutionId: stopTarget,
    });
  };

  /**
   * 主按钮唯一入口：动作由纯函数推导的结果决定（send / stop / disabled）。
   * 按钮上只有一个动作入口——绝不「先打断再发送」，也绝不在同一按钮上并列两个
   * 动作（删除独立打断行后的唯一写入口）。
   */
  const handlePrimaryAction = () => {
    if (primaryAction === "send") {
      handleSend();
      return;
    }
    if (primaryAction === "stop") {
      handleInterrupt();
    }
  };

  // ==== W4：官方队列动作（撤回 / 修改安全降级 / 重排 / 恢复运行）====
  /** 队列写面：与主按钮同一硬门（配对 + 就绪 + 代际新鲜）。 */
  const queueWritable = gateReason === null && !staleGeneration;
  /** 双层门：Tuvis `queueEdit` 能力 + 官方 `availability.queueEdit.allowed`，任一未知/关闭即关。 */
  const queueEditAllowed =
    session?.capabilities?.queueEdit?.enabled === true &&
    session.queue?.availability?.queueEditAllowed === true;
  /** 恢复自动处理的独立能力槽位（与「撤回」分开授权；未知 = 关）。 */
  const queueResumeAllowed = session?.capabilities?.queueResume?.enabled === true;
  /** 队列动作单写槽（与主按钮的 `busy` 同源，这里只用于队列入口的早退判断）。 */
  const queueBusy = queueBusyItemId !== null || queueBusyResume;

  /**
   * 轮询**权威 GET** 直到判定成立（超时 → null）。
   *
   * 只认「同会话 + 同代际 + ready + 队列已知」的**落地**投影：本地 state 可能是
   * 动作之前的快照，绝不能拿它当「已经撤回/已经恢复」的证据。`refresh()` 的返回值
   * 由 `useZcodeControl` 保证是本次真正落地的那一份。
   */
  const waitFreshQueue = async (
    generation: number,
    judge: (queue: QueueView) => boolean
  ): Promise<QueueView | null> => {
    const deadline = Date.now() + QUEUE_CONFIRM_TIMEOUT_MS;
    for (;;) {
      const view = await refresh();
      if (
        view !== null &&
        view.sessionId === sessionId &&
        view.generation === generation &&
        view.ready &&
        view.queue?.known === true &&
        judge(view.queue)
      ) {
        return view.queue;
      }
      if (Date.now() >= deadline) return null;
      await sleep(QUEUE_CONFIRM_POLL_MS);
    }
  };

  /**
   * 等一份新鲜队列说明项目是否仍在。
   *
   * 项目消失只说明「当前不在队列」，不能区分是撤回还是并发消费；`present` 是仍在，
   * `unknown` 是未拿到新鲜队列。此观察**不证明删除因果**，修改路径只提供人工复制。
   */
  const waitForQueueItemAbsent = async (
    generation: number,
    itemId: string
  ): Promise<"absent" | "present" | "unknown"> => {
    const deadline = Date.now() + QUEUE_CONFIRM_TIMEOUT_MS;
    let seen = false;
    for (;;) {
      const view = await refresh();
      if (
        view !== null &&
        view.sessionId === sessionId &&
        view.generation === generation &&
        view.ready &&
        view.queue?.known === true
      ) {
        seen = true;
        if (!view.queue.items.some((item) => item.inputId === itemId)) return "absent";
      }
      if (Date.now() >= deadline) return seen ? "present" : "unknown";
      await sleep(QUEUE_CONFIRM_POLL_MS);
    }
  };

  /**
   * 「修改」的安全降级（计划 §5.3）：请求撤回后观察新鲜队列。宿主不提供删除因果，
   * 因而项目消失时也不自动回填（它可能已被消费）；完整原文只交给用户手动复制。
   */
  const deleteAndOfferOriginal = async (args: {
    itemId: string;
    original: string;
    generation: number;
  }) => {
    setQueueBusyItemId(args.itemId);
    try {
      const receipt = await runAction({
        kind: "queueDelete",
        sessionId,
        generation: args.generation,
        queueItemId: args.itemId,
      });
      if (receipt.state === "unknown") {
        // 结果不确定：不回填、不重发；原文留在「复制原文」兜底里。
        setQueueNotice({ state: "uncertain", original: args.original });
        void refresh();
        return;
      }
      if (receipt.state === "rejected" || receipt.state === "send_failed") {
        setQueueNotice({ state: "error", reason: receipt.reasonCode ?? "unknown" });
        void refresh();
        return;
      }
      if (receipt.state === "noop") {
        setQueueNotice({ state: "unchanged" });
        void refresh();
        return;
      }
      const outcome = await waitForQueueItemAbsent(args.generation, args.itemId);
      if (outcome !== "absent") {
        setQueueNotice(
          outcome === "present"
            ? { state: "stale" }
            : { state: "uncertain", original: args.original }
        );
        void refresh();
        return;
      }
      // 防止切会话/换代后，把旧项目结果显示在新会话。
      const latest = sessionRef.current;
      if (
        latest === null ||
        latest.sessionId !== sessionId ||
        latest.generation !== args.generation
      ) {
        setQueueNotice({ state: "uncertain", original: args.original });
        return;
      }
      setQueueNotice({ state: "not-queued", original: args.original });
    } catch (error) {
      setQueueNotice({ state: "error", reason: queueErrorCode(error) });
      void refresh();
    } finally {
      setQueueBusyItemId(null);
    }
  };

  /** 「撤回」：只删除，不回填、不触碰当前草稿。 */
  const handleQueueDelete = (itemId: string) => {
    if (queueBusy || inFlightRef.current) return;
    const view = sessionRef.current;
    const item = view?.queue?.items.find((candidate) => candidate.inputId === itemId);
    if (view === null || item === undefined || !queueWritable || !queueEditAllowed) return;
    if (item.kind !== "sendText" || !dispatchWritable(item)) return;
    setQueueNotice(null);
    setCopyFallback(null);
    setCopyDone(false);
    setQueueBusyItemId(itemId);
    void (async () => {
      try {
        const receipt = await runAction({
          kind: "queueDelete",
          sessionId,
          generation: view.generation,
          queueItemId: itemId,
        });
        if (receipt.state === "unknown") {
          setQueueNotice({ state: "uncertain" });
          void refresh();
          return;
        }
        if (receipt.state === "rejected" || receipt.state === "send_failed") {
          setQueueNotice({ state: "error", reason: receipt.reasonCode ?? "unknown" });
          void refresh();
          return;
        }
        if (receipt.state === "noop") {
          setQueueNotice({ state: "unchanged" });
          void refresh();
          return;
        }
        // ACK 只到「撤回中」：完成只能由新鲜队列确认（项消失）。
        const outcome = await waitForQueueItemAbsent(view.generation, itemId);
        if (outcome === "absent") setQueueNotice({ state: "not-queued" });
        else setQueueNotice(outcome === "present" ? { state: "stale" } : { state: "uncertain" });
        void refresh();
      } catch (error) {
        setQueueNotice({ state: "error", reason: queueErrorCode(error) });
        void refresh();
      } finally {
        setQueueBusyItemId(null);
      }
    })();
  };

  /** 「修改」：先取完整原文；队列消失后只提供人工复制，不自动回填或发送。 */
  const handleQueueEdit = (itemId: string) => {
    if (queueBusy || inFlightRef.current) return;
    const view = sessionRef.current;
    const item = view?.queue?.items.find((candidate) => candidate.inputId === itemId);
    if (view === null || item === undefined || !queueWritable || !queueEditAllowed) return;
    if (item.kind !== "sendText" || item.hasAttachments || !dispatchWritable(item)) return;
    const original = item.text;
    setQueueNotice(null);
    setCopyFallback(null);
    setCopyDone(false);
    void deleteAndOfferOriginal({
      itemId,
      original,
      generation: view.generation,
    });
  };

  /** 「移到最前/上移/下移」：目标一律是**显式**官方项 ID（绝不传 null / 不猜下标）。 */
  const handleQueueMove = (itemId: string, beforeQueueItemId: string) => {
    if (queueBusy || inFlightRef.current) return;
    const view = sessionRef.current;
    if (view === null || !queueWritable || !queueEditAllowed) return;
    // 队列已变（目标项消失）→ 不提交：服务端也会拒，这里先收手等下一次刷新。
    if (!view.queue?.items.some((item) => item.inputId === beforeQueueItemId)) return;
    setQueueNotice(null);
    setQueueBusyItemId(itemId);
    void (async () => {
      try {
        const receipt = await runAction({
          kind: "queueReorder",
          sessionId,
          generation: view.generation,
          queueItemId: itemId,
          beforeQueueItemId,
        });
        if (receipt.state === "accepted" || receipt.state === "confirmed") {
          void refresh();
          return;
        }
        setQueueNotice(
          receipt.state === "unknown"
            ? { state: "uncertain" }
            : { state: "error", reason: receipt.reasonCode ?? "unknown" }
        );
        void refresh();
      } catch (error) {
        setQueueNotice({ state: "error", reason: queueErrorCode(error) });
        void refresh();
      } finally {
        setQueueBusyItemId(null);
      }
    })();
  };

  /**
   * 「恢复运行」：只发 `queueResume`（绝不自动发送/自动点第二条）。只有新鲜队列
   * `paused=false` 才显示「已恢复」——那不代表被打断的回合会重启，也不代表下一条
   * 已经在跑（文案不暗示）。
   */
  const handleQueueResume = () => {
    if (queueBusy || inFlightRef.current) return;
    const view = sessionRef.current;
    if (view === null || !queueWritable || !queueResumeAllowed) return;
    if (view.queue?.paused !== true) return;
    setQueueNotice(null);
    setResumeConfirmed(false);
    setLocalQueueBusy(false);
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    setPriorityPrompt(null);
    setEditConflict(null);
    setEditPreflight(null);
    setQueueRecovery(null);
    editedFromRef.current = null;
    setQueueBusyResume(true);
    void (async () => {
      try {
        const receipt = await runAction({
          kind: "queueResume",
          sessionId,
          generation: view.generation,
        });
        if (receipt.state === "unknown") {
          setQueueNotice({ state: "uncertain" });
          void refresh();
          return;
        }
        if (receipt.state === "rejected" || receipt.state === "send_failed") {
          setQueueNotice({ state: "error", reason: receipt.reasonCode ?? "unknown" });
          void refresh();
          return;
        }
        if (receipt.state === "noop") {
          setQueueNotice({ state: "unchanged" });
          void refresh();
          return;
        }
        const queue = await waitFreshQueue(view.generation, (fresh) => fresh.paused === false);
        if (queue === null) {
          setQueueNotice({ state: "uncertain" });
          void refresh();
          return;
        }
        setResumeConfirmed(true);
      } catch (error) {
        setQueueNotice({ state: "error", reason: queueErrorCode(error) });
        void refresh();
      } finally {
        setQueueBusyResume(false);
      }
    })();
  };

  // ==== Q6：Tuvis 本地待发（入队/插队/再编辑/撤回/继续）====
  const localQueueWritable = gateReason === null && !staleGeneration;

  // Unknown/停止/派发/重启屏障的人工核对入口：只在有本地队列时读取；失败不污染写面。
  const localQueueVersion = localQueue?.version ?? null;
  // 四类待核对结果任一存在时，继续队列/插队都禁用并给出原因（Task A）。
  const localQueueReviewRequired =
    queueRecovery !== null &&
    (queueRecovery.priority.length > 0 ||
      queueRecovery.manualStopRequestId !== null ||
      queueRecovery.dispatchActionId !== null ||
      queueRecovery.unconfirmedActionId !== null);
  useEffect(() => {
    if (localQueueVersion === null) {
      setQueueRecovery(null);
      return;
    }
    let alive = true;
    void getZcodeQueueRecovery(sessionId)
      .then((view) => {
        if (alive) setQueueRecovery(view);
      })
      .catch(() => {
        if (alive) setQueueRecovery(null);
      });
    return () => {
      alive = false;
    };
  }, [sessionId, localQueueVersion]);

  const refreshLocalView = async () => {
    await refreshLocalQueue();
    // 会话投影也重拉：官方运行态/队列可能在同一帧变化，单条编排的后续判断要新鲜。
    void refresh();
  };

  const runPriority = (itemId: string, version: number, executionId: string | null) => {
    if (!localQueueWritable || localQueueReviewRequired || inFlightRef.current) return;
    const view = sessionRef.current;
    if (view === null) return;
    const heldQueue =
      view.inputRouting?.mode === "choice" && (view.queue?.items.length ?? 0) > 0
        ? {
            disposition: "keepQueueAndSend" as const,
            expectedQueueItemIds: view.queue?.items.map((item) => item.inputId) ?? [],
          }
        : undefined;
    setPriorityPrompt(null);
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    void prioritizeZcodeMessage({
      requestId: newActionId(),
      itemId,
      expectedVersion: version,
      confirmStop: executionId !== null,
      expectedExecutionId: executionId,
      ...(heldQueue === undefined ? {} : { heldQueue }),
    })
      .then(async (operation) => {
        if (!aliveRef.current) return;
        if (operation.state === "failed") {
          const code = operation.receipt?.reasonCode ?? operation.stopFailure?.code ?? "unknown";
          setLocalQueueError(isZcodeErrorCode(code) ? code : "unknown");
        } else if (operation.state === "completed") {
          setLocalQueueNotice("priority_done");
        } else if (operation.receipt !== null) {
          setLocalQueueNotice(
            executionId === null ? "priority_send_unknown" : "priority_stopped_send_unknown"
          );
        } else if (operation.stopFailure?.phase === "before_write") {
          setLocalQueueNotice(
            executionId === null ? "priority_not_sent" : "priority_stopped_not_sent"
          );
        } else {
          setLocalQueueNotice(executionId === null ? "priority_send_unknown" : "priority_unknown");
        }
        await refreshLocalView();
      })
      .catch((error: unknown) => {
        if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (aliveRef.current) setLocalQueueBusy(false);
      });
  };

  const handleLocalPrioritize = (itemId: string, version: number) => {
    if (!localQueueWritable || localQueueReviewRequired || inFlightRef.current) return;
    // 宿主未开闸/目标歧义：入口本应禁用；这里再守一层，零 POST 并如实说明原因。
    if (localQueueJumpPath === "unsupported") {
      setLocalQueueError(localQueueJumpErrorCode);
      return;
    }
    if (!running) {
      runPriority(itemId, version, null);
      return;
    }
    if (stopTarget === null) {
      setLocalQueueError("target_ambiguous");
      return;
    }
    setLocalQueueError(null);
    setLocalQueueNotice(null);
    // 打开即绑定目标回合（此处的唯一 primaryTurn）；确认时不再重新挑选。
    setPriorityPrompt({ itemId, version, executionId: stopTarget });
  };

  const applyEditResult = (result: EditResult, merge: boolean) => {
    // 快照未携带可核验的项目归属，保留服务端快照，避免把未知路径贴到当前项目。
    if (result.draft.attachments.length > 0) {
      setLocalQueueError("unknown");
      return;
    }
    const owner = {
      pairingEpoch: currentPairingEpoch(),
      sessionId,
      projectPath: projectPath ?? "",
    };
    const restored = result.draft.attachments.map((attachment) => ({
      id: newAttachmentId(),
      name: attachment.name,
      isImage: attachment.isImage,
      status: "ready" as const,
      path: attachment.path,
      zcodeOwner: owner,
    }));
    if (merge) {
      updateDraft(
        draftRef.current.length === 0
          ? result.draft.text
          : `${draftRef.current}\n${result.draft.text}`
      );
      setAttachments((prev) => [...prev, ...restored]);
    } else {
      // C07：整批替换前只撤销**被替换条目自己的那次上传**并释放其租约。
      // 取回的快照条目没有在途上传，不会继承旧租约；迟到的旧回调因租约已释放
      // 无法命中，也就不会禁用新入口或写回新批次。
      for (const attachment of attachmentsRef.current) {
        const upload = uploadCtrlsRef.current.get(attachment.id);
        if (upload) {
          workspaceSendBinding?.releaseAttachmentUpload(attachment.id, upload.attempt);
          upload.controller.abort();
          uploadCtrlsRef.current.delete(attachment.id);
        } else if (attachment.zcodeUploadAttempt !== undefined) {
          workspaceSendBinding?.releaseAttachmentUpload(
            attachment.id,
            attachment.zcodeUploadAttempt
          );
        }
      }
      updateDraft(result.draft.text);
      setAttachments(restored);
    }
    editedFromRef.current = result.requestId;
    setEditConflict(null);
    setLocalQueueNotice("edit_restored");
    void refreshLocalView();
  };

  /** 附件版本戳：正文/附件在请求期间任一变化，替换都必须重新确认。 */
  const attachmentStamp = () =>
    attachmentsRef.current
      .map((attachment) =>
        JSON.stringify([
          attachment.id,
          attachment.zcodeUploadAttempt,
          attachment.status,
          attachment.path,
          attachment.name,
          attachment.isImage,
        ])
      )
      .join("\u0001");

  // 上传中或失败的附件仍属于当前草稿，不能被取回的快照静默替换。
  const hasDraftToProtect = () =>
    draftRef.current.trim().length > 0 || attachmentsRef.current.length > 0;

  const runLocalEdit = (
    itemId: string,
    version: number,
    intent: "auto" | "replace" | "merge",
    expectedReplace?: { text: string; attachments: string }
  ) => {
    if (!localQueueWritable || inFlightRef.current) return;
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    void editZcodeQueuedMessage({ requestId: newActionId(), itemId, expectedVersion: version })
      .then((result) => {
        if (!aliveRef.current) return;
        if (intent === "merge") {
          applyEditResult(result, true);
          return;
        }
        if (
          (intent === "auto" && hasDraftToProtect()) ||
          (intent === "replace" &&
            expectedReplace !== undefined &&
            (draftRef.current !== expectedReplace.text ||
              attachmentStamp() !== expectedReplace.attachments))
        ) {
          // 请求期间草稿/附件变化：不覆盖，交给显式选择；取消不删快照。
          setEditConflict({ requestId: result.requestId, result });
          return;
        }
        applyEditResult(result, false);
      })
      .catch((error: unknown) => {
        if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (aliveRef.current) setLocalQueueBusy(false);
      });
  };

  const handleLocalEdit = (itemId: string, version: number) => {
    if (!localQueueWritable || inFlightRef.current) return;
    // 快照缺少可核验的项目来源；在撤回原队列项之前保守拦住含附件的取回。
    const item = localQueue?.items.find((entry) => entry.itemId === itemId);
    if (!item || item.hasAttachments) {
      setLocalQueueError("unknown");
      return;
    }
    // 先处理已知草稿冲突：取消时零 edit POST，原排队项不被撤回、也不产生快照。
    if (hasDraftToProtect()) {
      setLocalQueueError(null);
      setEditPreflight({ itemId, version });
      return;
    }
    runLocalEdit(itemId, version, "auto");
  };

  const handleRecoverEdit = (requestId: string) => {
    if (!localQueueWritable || inFlightRef.current) return;
    setLocalQueueError(null);
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    void getZcodeEditSnapshot(requestId)
      .then((result) => {
        if (!aliveRef.current) return;
        if (hasDraftToProtect()) {
          setEditConflict({ requestId, result });
        } else {
          applyEditResult(result, false);
        }
      })
      .catch((error: unknown) => {
        if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (aliveRef.current) setLocalQueueBusy(false);
      });
  };

  const handleEditConflictCancel = () => {
    // 已经撤回的项其快照是唯一恢复入口：取消只关对话框，绝不 finish/删除。
    setEditConflict(null);
    void refreshLocalView();
  };

  const handleLocalRetract = (itemId: string, version: number) => {
    if (!localQueueWritable || inFlightRef.current) return;
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    void retractZcodeQueuedMessage({ requestId: newActionId(), itemId, expectedVersion: version })
      .then(() => {
        if (!aliveRef.current) return;
        setLocalQueueNotice("retracted");
        return refreshLocalView();
      })
      .catch((error: unknown) => {
        if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (aliveRef.current) setLocalQueueBusy(false);
      });
  };

  const handleLocalResume = () => {
    if (
      !localQueueWritable ||
      localQueueReviewRequired ||
      inFlightRef.current ||
      localQueue === null
    ) {
      return;
    }
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    void resumeZcodeLocalQueue({
      requestId: newActionId(),
      sessionId,
      expectedQueueVersion: localQueue.version,
    })
      .then(() => {
        if (!aliveRef.current) return;
        setLocalQueueNotice("resumed");
        return refreshLocalView();
      })
      .catch((error: unknown) => {
        if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (aliveRef.current) setLocalQueueBusy(false);
      });
  };

  const acknowledgeRecovery = (
    kind: "priority_stop" | "manual_stop" | "dispatch" | "unconfirmed",
    subjectId: string
  ) => {
    if (!localQueueWritable || inFlightRef.current) return;
    // F05 修复轮 2：确认恢复的整条链（ack → 两次读 → 自动 continue）冻结配对代际
    const pairingEpochAtStart = currentPairingEpoch();
    const stalePairing = () => !isPairingEpochCurrent(pairingEpochAtStart);
    setLocalQueueNotice(null);
    setLocalQueueError(null);
    inFlightRef.current = true;
    setLocalQueueBusy(true);
    void acknowledgeZcodeQueueRecovery({
      requestId: newActionId(),
      sessionId,
      kind,
      subjectId,
    })
      .then(async () => {
        if (!aliveRef.current || stalePairing()) return;
        setLocalQueueNotice("recovery_reviewed");
        // 先取核对后的新鲜队列：resume 的 CAS 版本必须是 ack 之后的值。
        const reviewed = await refreshLocalQueue();
        if (!aliveRef.current || stalePairing()) return;
        void refresh();
        const view = await getZcodeQueueRecovery(sessionId).catch(() => null);
        if (!aliveRef.current || stalePairing()) return;
        setQueueRecovery(view);
        // 「确认并继续队列」：仅重启屏障在确认后自动继续一次；其他核对仍保持暂停，
        // 由用户显式点「继续队列」。队列为空/刷新失败都绝不伪造 resume 成功。
        if (kind !== "unconfirmed" || reviewed === null || reviewed.autoDrain) return;
        // 两次异步读之后、真正 resume POST 前再核配对代际
        if (stalePairing()) return;
        try {
          await resumeZcodeLocalQueue({
            requestId: newActionId(),
            sessionId,
            expectedQueueVersion: reviewed.version,
          });
          if (!aliveRef.current || stalePairing()) return;
          setLocalQueueNotice("resumed");
          void refresh();
          await refreshLocalQueue();
        } catch (error) {
          if (stalePairing()) return;
          // 已确认状态保留（recovery_reviewed + 屏障已清），只如实显示 resume 失败原因。
          if (aliveRef.current) setLocalQueueError(queueErrorCode(error));
        }
      })
      .catch((error: unknown) => {
        if (!stalePairing() && aliveRef.current) setLocalQueueError(queueErrorCode(error));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (!stalePairing() && aliveRef.current) setLocalQueueBusy(false);
      });
  };

  /** 「复制原文」人工兜底：剪贴板不可用（非安全上下文/jsdom）→ 只读文本框给全文。 */
  const copyOriginal = async (text: string) => {
    setCopyDone(false);
    try {
      if (navigator.clipboard?.writeText !== undefined) {
        await navigator.clipboard.writeText(text);
        setCopyDone(true);
        return;
      }
    } catch {
      // 权限/非安全上下文：落到只读文本框。
    }
    setCopyFallback(text);
  };

  // 模型/档位：目录只来自 session.selection；供应商分组来自官方目录。provider
  // 只改变本地待选组合（零 POST），选定模型后才提交一次完整三元组。
  const selection = session?.selection ?? null;
  const [pendingProvider, setPendingProvider] = useState<string | null>(null);
  const [pendingModel, setPendingModel] = useState<string | null>(null);
  /** 思考档位的本地待选值：服务端旧 thought 要等回执落地，不能立刻把 select 拉回。 */
  const [pendingThought, setPendingThought] = useState<string | null>(null);
  /** 旧版本未知 provider 确认弹窗已移除：可用性由宿主运行时判定。 */
  const providerGroups = selection?.providers ?? [];
  const activeProviderId = pendingProvider ?? selection?.provider ?? "";
  // 目录里的 available/availabilityKnown 只保留展示语义，不再阻止选择。
  const activeProvider =
    providerGroups.find((candidate) => candidate.providerId === activeProviderId) ?? null;
  const activeModels =
    activeProvider?.models ??
    (selection !== null && activeProviderId === selection.provider ? selection.models : []);
  const preferredModel =
    pendingModel ??
    (selection !== null && activeProviderId === selection.provider ? selection.model : null);
  const currentChoice =
    activeModels.find((choice) => choice.modelId === preferredModel) ?? activeModels[0] ?? null;
  // 官方配置落地（或切会话清空）后回到服务端当前组合；失败/在途期间保留用户待选值。
  useEffect(() => {
    setPendingProvider(null);
    setPendingModel(null);
    setPendingThought(null);
  }, [selection?.provider, selection?.model, selection?.thought]);

  // ==== R10：协作模式（独立能力槽；ACK 不乐观改确认标签）====
  const modeView = selection?.mode ?? null;
  const effectiveMode = modeView?.effectiveMode ?? null;
  const [pendingMode, setPendingMode] = useState<CollaborationMode | "">("");
  const [modeConfirmOpen, setModeConfirmOpen] = useState(false);
  useEffect(() => {
    setPendingMode(effectiveMode ?? "");
    setModeConfirmOpen(false);
  }, [effectiveMode, sessionId]);
  const modeLabels: Record<CollaborationMode, string> = {
    plan: "mobile.zcodeControl.modePlan",
    build: "mobile.zcodeControl.modeBuild",
    guarded: "mobile.zcodeControl.modeGuarded",
    yolo: "mobile.zcodeControl.modeYolo",
    edit: "mobile.zcodeControl.modeEdit",
  };
  const modeEnabled =
    gateReason === null &&
    session !== null &&
    session.capabilities.mode?.enabled === true &&
    !staleGeneration &&
    modeView !== null;
  const submitMode = (mode: CollaborationMode) => {
    if (session === null || !modeEnabled) return;
    runOnce({
      kind: "mode",
      sessionId,
      generation: session.generation,
      mode,
      confirmFullAccess: mode === "yolo",
    });
  };
  const applyMode = () => {
    if (pendingMode === "" || pendingMode === effectiveMode) return;
    if (pendingMode === "yolo") {
      setModeConfirmOpen(true);
      return;
    }
    submitMode(pendingMode);
  };
  const selectionEnabled =
    gateReason === null &&
    session?.capabilities.model.enabled === true &&
    session.capabilities.thoughtLevel.enabled === true;
  const selectionReason =
    gateReason ??
    session?.capabilities.model.reasonCode ??
    session?.capabilities.thoughtLevel.reasonCode ??
    "unknown";
  const currentThought =
    pendingThought ??
    (selection?.thought != null && currentChoice?.thoughtLevels.includes(selection.thought)
      ? selection.thought
      : (currentChoice?.thoughtLevels[0] ?? ""));

  const submitSelection = (
    model: string,
    thought: string,
    provider?: string,
    edited?: SelectionFieldIntent
  ) => {
    if (session === null || !selectionEnabled || thought === "") return;
    runOnce({
      kind: "selection",
      sessionId,
      generation: session.generation,
      ...(provider === undefined ? {} : { provider }),
      model,
      thought,
      ...(edited === undefined ? {} : { edited }),
    });
  };

  const handleProviderChange = (providerId: string) => {
    if (selection === null || providerId === activeProviderId) return;
    // 只更新待选组合；不写 provider-only 中间态。可用性不阻止选择。
    setPendingProvider(providerId);
    setPendingModel(null);
    setPendingThought(null);
  };

  // 2026-11-04 用户裁决：下拉只改**本地待选**，点「确认修改」才构成一次配置变更
  // （显式生效时间点；弱网下即时提交的「选不上/被拉回」不再发生——失败时待选保留，
  // 可以直接再点确认重试）。
  const handleModelChange = (modelId: string) => {
    if (selection === null) return;
    const resolved = resolveModelChoice(selection, activeProviderId, modelId);
    if (resolved === null) return;
    setPendingModel(resolved.model);
    setPendingThought(null);
  };

  const handleThoughtChange = (thought: string) => {
    if (selection === null || currentChoice?.thoughtLevels.includes(thought) !== true) return;
    setPendingThought(thought);
  };

  // 待选是否偏离当前生效组合（确认按钮的使能条件；pending 值与当前值相同视作无变化）。
  const selectionDirty =
    selection !== null &&
    ((pendingProvider !== null && pendingProvider !== selection.provider) ||
      (pendingModel !== null && pendingModel !== selection.model) ||
      (pendingThought !== null && pendingThought !== selection.thought));

  /** 确认修改：把本地待选组合一次性提交为完整三元组（由宿主返回真实错误）。 */
  const applySelection = () => {
    if (session === null || selection === null || !selectionEnabled || !selectionDirty) return;
    const modelId = pendingModel ?? currentChoice?.modelId ?? selection.model;
    const resolved = resolveModelChoice(selection, activeProviderId, modelId);
    if (resolved === null) return;
    const thought = pendingThought ?? resolved.thought;
    if (thought === "") return;
    // 显式编辑意图：换 provider 会重置 model/thought 待选，组合必须整体成立，
    // 因此 provider 变更视同三项一起编辑；改 model 视同 model+thought 一起编辑。
    // 写前权威回读只替换**未编辑**字段，不用本地旧组合覆盖宿主。
    const providerEdited = providerGroups.length > 0 && activeProviderId !== selection.provider;
    const modelEdited = providerEdited || pendingModel !== null;
    submitSelection(
      resolved.model,
      thought,
      providerGroups.length === 0 ? undefined : activeProviderId,
      {
        provider: providerEdited,
        model: modelEdited,
        thought: modelEdited || pendingThought !== null,
      }
    );
  };

  // ==== T08：共享会话选项槽（协作模式独立；provider/model/thought 一组确认）====
  const zcodeOptionContext = {
    selectionEnabled,
    selectionReason: zcodeReasonText(selectionReason),
    modeEnabled,
    modeReason: session?.capabilities.mode?.reasonCode
      ? zcodeReasonText(session.capabilities.mode.reasonCode)
      : null,
    blockedReason: gateReason === null ? null : zcodeReasonText(gateReason),
  };
  const zcodeOptionProjection = projectZcodeOptions(selection, zcodeOptionContext);

  const receiptOutcomes = (
    keys: readonly string[],
    receipt: ActionReceipt
  ): SessionOptionWriteOutcome[] => {
    const state: SessionOptionWriteOutcome["state"] =
      receipt.state === "confirmed" || receipt.state === "noop"
        ? "confirmed"
        : receipt.state === "accepted"
          ? "accepted"
          : receipt.state === "unknown"
            ? "unknown"
            : "failed";
    const message =
      state === "failed" || state === "unknown"
        ? zcodeReasonText(receipt.reasonCode ?? "unknown")
        : null;
    return keys.map((key) => ({ key, state, message }));
  };

  /** 槽位 Apply：selection 三元组一次提交；协作模式独立提交。两者都不发消息。 */
  const applyZcodeOptions = async (
    changes: readonly SessionOptionChange[]
  ): Promise<readonly SessionOptionWriteOutcome[]> => {
    if (session === null || selection === null) {
      return changes.map((change) => ({
        key: change.key,
        state: "failed",
        message: zcodeReasonText(gateReason ?? "not_ready"),
      }));
    }
    const outcomes: SessionOptionWriteOutcome[] = [];
    const deadlineAt = Date.now() + ZCODE_SUBMIT_TIMEOUT_MS;
    const readWithinDeadline = () =>
      new Promise<Awaited<ReturnType<typeof refresh>>>((resolve, reject) => {
        const remaining = deadlineAt - Date.now();
        if (remaining <= 0) {
          reject(new Error("zcode_apply_timeout"));
          return;
        }
        const timer = setTimeout(() => reject(new Error("zcode_apply_timeout")), remaining);
        refresh().then(
          (value) => {
            clearTimeout(timer);
            resolve(value);
          },
          (error: unknown) => {
            clearTimeout(timer);
            reject(error);
          }
        );
      });
    const pairingEpochAtStart = currentPairingEpoch();
    const generationAtStart = session.generation;
    const stillCurrent = () =>
      isPairingEpochCurrent(pairingEpochAtStart) &&
      sessionRef.current?.sessionId === sessionId &&
      sessionRef.current.generation === generationAtStart;
    const valueOf = (key: string) => changes.find((change) => change.key === key)?.value;
    const selectionKeys = changes
      .map((change) => change.key)
      .filter(
        (key) =>
          key === ZCODE_OPTION_KEYS.provider ||
          key === ZCODE_OPTION_KEYS.model ||
          key === ZCODE_OPTION_KEYS.thought
      );
    if (selectionKeys.length > 0) {
      // 缺省值必须取**当前生效组合**（不含旧工具带里尚未确认的 pending 值）：
      // 槽位只负责自己这一组字段，不得替另一个入口提交未确认的待选。
      const baseProvider = selection.provider;
      const baseModels =
        selection.providers?.find((group) => group.providerId === baseProvider)?.models ??
        selection.models;
      const baseModel =
        baseModels.find((model) => model.modelId === selection.model) ?? baseModels[0] ?? null;
      const baseThought =
        selection.thought !== null && baseModel?.thoughtLevels.includes(selection.thought)
          ? selection.thought
          : (baseModel?.thoughtLevels[0] ?? "");
      const draft = {
        [ZCODE_OPTION_KEYS.provider]: valueOf(ZCODE_OPTION_KEYS.provider) ?? baseProvider,
        [ZCODE_OPTION_KEYS.model]: valueOf(ZCODE_OPTION_KEYS.model) ?? selection.model,
        [ZCODE_OPTION_KEYS.thought]: valueOf(ZCODE_OPTION_KEYS.thought) ?? baseThought,
      };
      const resolved = resolveZcodeSelection(selection, draft);
      if (resolved === null) {
        outcomes.push(
          ...selectionKeys.map((key) => ({
            key,
            state: "failed" as const,
            message: zcodeReasonText("not_ready"),
          }))
        );
        return outcomes;
      } else {
        try {
          // 槽位本次实际改动的键 = 显式编辑意图；provider/model 变更会连带提交
          // 重新解析出的 thought，组合必须整体成立。
          const providerEdited = selectionKeys.includes(ZCODE_OPTION_KEYS.provider);
          const modelEdited = providerEdited || selectionKeys.includes(ZCODE_OPTION_KEYS.model);
          const sentSelection: { current: Extract<ControlAction, { kind: "selection" }> | null } = {
            current: null,
          };
          const receipt = await runAction(
            {
              kind: "selection",
              sessionId,
              generation: session.generation,
              ...(providerGroups.length === 0 ? {} : { provider: resolved.provider }),
              model: resolved.model,
              thought: resolved.thought,
              edited: {
                provider: providerEdited,
                model: modelEdited,
                thought: modelEdited || selectionKeys.includes(ZCODE_OPTION_KEYS.thought),
              },
            },
            {
              awaitReadback: true,
              deadlineAt,
              onPrepared: (prepared) => {
                if (prepared.kind === "selection") sentSelection.current = prepared;
              },
            }
          );
          outcomes.push(...receiptOutcomes(selectionKeys, receipt));
          if (
            !stillCurrent() ||
            (receipt.state !== "confirmed" &&
              receipt.state !== "noop" &&
              receipt.state !== "accepted")
          ) {
            return outcomes;
          }
          // 两步 Apply 中，第二步必须等第一步的权威回读完成再写。
          if (valueOf(ZCODE_OPTION_KEYS.collaboration) !== undefined) {
            const fresh = await readWithinDeadline();
            const sent = sentSelection.current;
            if (
              !stillCurrent() ||
              fresh === null ||
              fresh.sessionId !== sessionId ||
              fresh.generation !== generationAtStart ||
              !fresh.ready ||
              !sent ||
              (sent.provider !== undefined && fresh.selection?.provider !== sent.provider) ||
              fresh.selection?.model !== sent.model ||
              fresh.selection.thought !== sent.thought
            ) {
              return outcomes.map((outcome) => ({ ...outcome, state: "unknown" as const }));
            }
          }
        } catch (error) {
          const state = zcodeOptionWriteState(error);
          const message =
            error instanceof Error && error.message === "zcode_apply_timeout"
              ? i18n.t("mobile.sessionOptions.writeUnknown")
              : zcodeOptionErrorMessage(error);
          if (outcomes.length > 0)
            return changes.map((change) => ({
              key: change.key,
              state: "unknown" as const,
              message,
              preserveDraft: true,
            }));
          outcomes.push(
            ...selectionKeys.map((key) => ({
              key,
              state,
              message,
            }))
          );
          return outcomes;
        }
      }
    }

    if (!stillCurrent()) return [];
    const modeValue = valueOf(ZCODE_OPTION_KEYS.collaboration);
    if (modeValue !== undefined && modeValue !== "edit") {
      try {
        const receipt = await runAction(
          {
            kind: "mode",
            sessionId,
            generation: session.generation,
            mode: modeValue as CollaborationMode,
            confirmFullAccess: modeValue === "yolo",
          },
          { awaitReadback: true, deadlineAt }
        );
        outcomes.push(...receiptOutcomes([ZCODE_OPTION_KEYS.collaboration], receipt));
      } catch (error) {
        outcomes.push({
          key: ZCODE_OPTION_KEYS.collaboration,
          state: zcodeOptionWriteState(error),
          message: zcodeOptionErrorMessage(error),
        });
      }
    }

    // 回读证实：等待有序 GET 真正落地；未落地不把 confirmed 当后续提交基线。
    if (outcomes.some((outcome) => outcome.state !== "failed")) {
      let fresh: Awaited<ReturnType<typeof refresh>>;
      try {
        fresh = await readWithinDeadline();
      } catch {
        return changes.map((change) => ({
          key: change.key,
          state: "unknown" as const,
          message: i18n.t("mobile.sessionOptions.writeUnknown"),
          preserveDraft: true,
        }));
      }
      if (fresh === null) {
        return outcomes.map((outcome) =>
          outcome.state === "confirmed" ? { ...outcome, state: "accepted" as const } : outcome
        );
      }
    }
    return outcomes;
  };

  return (
    <div
      data-testid="zcode-control-panel"
      data-connection-state={connection?.state ?? "unknown"}
      className="shrink-0 border-t border-[var(--cb)] px-3 py-2"
    >
      {displayReason !== null && (
        <p
          data-testid="zcode-control-reason"
          data-reason-code={displayReason}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {zcodeReasonText(displayReason)}
        </p>
      )}
      {/* T8 冲突态「断开并抢回」：只在 conflict 出现。确认文案常驻按钮旁（点击即
          执行一次），busy 禁用；仍 conflict 只提示先关官方页面，失败显示冻结码原因。 */}
      {connection?.state === "conflict" && (
        <div className="mb-2">
          <button
            type="button"
            data-testid="zcode-takeover"
            disabled={takeoverBusy}
            onClick={handleTakeover}
            className="rounded-full border border-[var(--cb)] px-4 py-1 text-sm text-[var(--tx)] disabled:opacity-40"
          >
            {i18n.t(
              takeoverBusy ? "mobile.zcodeControl.takeoverBusy" : "mobile.zcodeControl.takeover"
            )}
          </button>
          <p data-testid="zcode-takeover-hint" className="mt-1 text-xs text-[var(--mut)]">
            {i18n.t("mobile.zcodeControl.takeoverHint")}
          </p>
          {takeoverStillConflict && (
            <p
              data-testid="zcode-takeover-still-conflict"
              className="mt-1 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.zcodeControl.takeoverStillConflict")}
            </p>
          )}
          {takeoverError !== null && (
            <p
              data-testid="zcode-takeover-error"
              data-reason-code={takeoverError}
              className="mt-1 text-xs text-[var(--mut)]"
            >
              {zcodeReasonText(takeoverError)}
            </p>
          )}
        </div>
      )}
      {receipt !== null && (
        <p
          data-testid="zcode-action-status"
          data-action-state={receipt.state}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {i18n.t(STATUS_KEYS[receipt.state] ?? "mobile.zcodeControl.statusUnknown")}
        </p>
      )}
      <QuestionDock
        pendingKey={questionSheetKey}
        testId="zcode-question-dock"
        controlPrefix="zcode-question-sheet"
      >
        {/* 多张 pending 并存：默认只展示一张「当前交互卡」，其余用紧凑小标签切换
          （「问答 1/3」「审批 2/3」）。切组不删卡——每张卡各自保留草稿与受理锁，
          绝不会把其他待处理请求静默丢掉。 */}
        {pendings.length > 1 && (
          <div
            data-testid="zcode-pending-tabs"
            role="tablist"
            aria-label={i18n.t("mobile.zcodeControl.pendingTabsAria")}
            className="mb-1 flex flex-wrap gap-1"
          >
            {pendings.map((pending, index) => {
              const selected = pending.interactionId === activePendingId;
              return (
                <button
                  key={pending.interactionId}
                  id={pendingDomId("zcode-pending-tab", pending.interactionId)}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  aria-controls={pendingDomId("zcode-pending-panel", pending.interactionId)}
                  data-testid={`zcode-pending-tab-${pending.interactionId}`}
                  data-active={selected ? "true" : "false"}
                  onClick={() => setPendingTabId(pending.interactionId)}
                  className={`rounded-full border px-2 py-0.5 text-xs ${
                    selected
                      ? "border-[var(--btnp)] bg-[var(--btnp)]/10 text-[var(--tx)]"
                      : "border-[var(--cb)] text-[var(--mut)]"
                  }`}
                >
                  {i18n.t(
                    pending.kind === "permission"
                      ? "mobile.zcodeControl.pendingTabPermission"
                      : isPendingPlanApproval(pending)
                        ? "mobile.zcodeControl.pendingTabPlanApproval"
                        : "mobile.zcodeControl.pendingTabQuestion",
                    { position: index + 1, total: pendings.length }
                  )}
                </button>
              );
            })}
          </div>
        )}
        {session !== null &&
          pendings.map((pending) => (
            // key 带代际：interaction 被替换或换代时整卡重挂（草稿/翻页/受理锁一并清空）。
            // 非当前组仍挂载但视觉隐藏：草稿与锁定各自保留，切回来即恢复。
            <div
              key={`${session.generation}:${pending.interactionId}`}
              id={pendingDomId("zcode-pending-panel", pending.interactionId)}
              // 多组并存才成组：只有那时这个容器才是某个 tab 的 tabpanel，
              // 单张卡没有 tab 指向它，不冒充 tabpanel 语义（避免悬空 aria-*）。
              role={pendings.length > 1 ? "tabpanel" : undefined}
              aria-labelledby={
                pendings.length > 1
                  ? pendingDomId("zcode-pending-tab", pending.interactionId)
                  : undefined
              }
              data-testid={`zcode-pending-slot-${pending.interactionId}`}
              data-question-sheet-branch
              data-active={pending.interactionId === activePendingId ? "true" : "false"}
              // hidden 与 inert 同时用：hidden 管视觉隐藏，inert 在**真实浏览器**里
              // 阻断隐藏组的 Tab/读屏/程序化激活（jsdom 未实现 inert 语义——其
              // focusing.js 里 inert 只有 TODO，故自动测试只能断属性存在；自动回环
              // 的实际隔离护栏是 hidden + 组内控件显式断言，浏览器侧语义列入实机待验）。
              // 多组卡内层 testid 同名，测试也必须 within(slot)。
              hidden={pending.interactionId !== activePendingId}
              inert={pending.interactionId !== activePendingId}
            >
              <ZcodePendingCard
                pending={pending}
                sessionId={sessionId}
                generation={session.generation}
                capabilities={session.capabilities}
                gateReason={gateReason}
                submitting={submitting}
                revision={session.revision}
                submit={runAction}
                // 只读卡/截断审批需要「打开官方页面」；链接未知时不挂入口（绝不伪造 URL）。
                onOpenOfficial={officialUrl === null ? undefined : openOfficial}
              />
            </div>
          ))}
      </QuestionDock>
      {queueRecovery !== null &&
        (queueRecovery.priority.length > 0 ||
          queueRecovery.manualStopRequestId !== null ||
          queueRecovery.dispatchActionId !== null ||
          queueRecovery.unconfirmedActionId !== null) && (
          <section
            data-testid="zcode-local-recovery"
            className="mb-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2"
          >
            <p className="text-xs font-medium text-[var(--tx)]">
              {i18n.t("mobile.zcodeControl.localQueueRecoveryTitle")}
            </p>
            <p className="mt-1 text-[11px] leading-4 text-[var(--mut)]">
              {i18n.t("mobile.zcodeControl.localQueueRecoveryHint")}
            </p>
            <div className="mt-2 flex flex-wrap gap-2">
              {queueRecovery.priority.map((entry) => (
                <button
                  key={`priority-${entry.requestId}`}
                  type="button"
                  data-testid="zcode-recovery-priority"
                  data-subject-id={entry.requestId}
                  disabled={busy || !localQueueWritable}
                  onClick={() => acknowledgeRecovery("priority_stop", entry.requestId)}
                  className="rounded-full border border-[var(--cb)] px-2 py-1 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.zcodeControl.localQueueRecoveryPriority")}
                </button>
              ))}
              {queueRecovery.manualStopRequestId !== null && (
                <button
                  type="button"
                  data-testid="zcode-recovery-manual-stop"
                  disabled={busy || !localQueueWritable}
                  onClick={() =>
                    acknowledgeRecovery("manual_stop", queueRecovery.manualStopRequestId as string)
                  }
                  className="rounded-full border border-[var(--cb)] px-2 py-1 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.zcodeControl.localQueueRecoveryStop")}
                </button>
              )}
              {queueRecovery.dispatchActionId !== null && (
                <button
                  type="button"
                  data-testid="zcode-recovery-dispatch"
                  disabled={busy || !localQueueWritable}
                  onClick={() =>
                    acknowledgeRecovery("dispatch", queueRecovery.dispatchActionId as string)
                  }
                  className="rounded-full border border-[var(--cb)] px-2 py-1 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.zcodeControl.localQueueRecoveryDispatch")}
                </button>
              )}
              {queueRecovery.unconfirmedActionId !== null && (
                <button
                  type="button"
                  data-testid="zcode-recovery-unconfirmed"
                  disabled={busy || !localQueueWritable}
                  onClick={() =>
                    acknowledgeRecovery("unconfirmed", queueRecovery.unconfirmedActionId as string)
                  }
                  className="rounded-full border border-[var(--cb)] px-2 py-1 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.zcodeControl.localQueueRecoveryRestart")}
                </button>
              )}
            </div>
          </section>
        )}
      {/* Tuvis 本地待发（Q6）：与官方队列分开来源；默认展开，显示位次/摘要/三按钮。 */}
      <ZcodeLocalQueuePanel
        view={localQueue}
        reviewRequired={localQueueReviewRequired}
        jump={localQueueJumpPath}
        jumpBlockedReason={localQueueJumpBlockedReason}
        busy={
          busy ||
          !localQueueWritable ||
          editConflict !== null ||
          editPreflight !== null ||
          priorityPrompt !== null
        }
        onPrioritize={handleLocalPrioritize}
        onEdit={handleLocalEdit}
        onRetract={handleLocalRetract}
        onResume={handleLocalResume}
        onRecoverEdit={handleRecoverEdit}
      />
      {localQueueNotice !== null && (
        <p
          data-testid="zcode-local-queue-notice"
          data-state={localQueueNotice}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {i18n.t(
            localQueueNotice === "added"
              ? "mobile.zcodeControl.localQueueAdded"
              : localQueueNotice === "priority_stopped_not_sent"
                ? "mobile.zcodeControl.localQueuePriorityStoppedNotSent"
                : localQueueNotice === "priority_not_sent"
                  ? "mobile.zcodeControl.localQueuePriorityNotSent"
                  : localQueueNotice === "priority_stopped_send_unknown"
                    ? "mobile.zcodeControl.localQueuePriorityStoppedSendUnknown"
                    : localQueueNotice === "priority_send_unknown"
                      ? "mobile.zcodeControl.localQueuePrioritySendUnknown"
                      : localQueueNotice === "priority_unknown"
                        ? "mobile.zcodeControl.localQueuePriorityUnknown"
                        : localQueueNotice === "priority_done"
                          ? "mobile.zcodeControl.localQueuePriorityDone"
                          : localQueueNotice === "retracted"
                            ? "mobile.zcodeControl.localQueueRetractDone"
                            : localQueueNotice === "resumed"
                              ? "mobile.zcodeControl.localQueueResumeDone"
                              : localQueueNotice === "edit_restored"
                                ? "mobile.zcodeControl.localQueueEditRestored"
                                : localQueueNotice === "recovery_reviewed"
                                  ? "mobile.zcodeControl.localQueueRecoveryReviewed"
                                  : "mobile.zcodeControl.localQueueEditConflict"
          )}
        </p>
      )}
      {localQueueError !== null && (
        <p
          data-testid="zcode-local-queue-error"
          data-reason-code={localQueueError}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {zcodeReasonText(localQueueError)}
        </p>
      )}
      {priorityPrompt !== null && (
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="zcode-priority-title"
          data-testid="zcode-priority-dialog"
          className="mb-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2"
        >
          <p id="zcode-priority-title" className="text-xs font-medium text-[var(--tx)]">
            {i18n.t("mobile.zcodeControl.localQueuePriorityTitle")}
          </p>
          <p className="mt-1 text-[11px] leading-4 text-[var(--mut)]">
            {i18n.t("mobile.zcodeControl.localQueuePriorityHint")}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <button
              type="button"
              data-testid="zcode-priority-confirm"
              onClick={() => {
                const current = sessionRef.current;
                const works = current?.control?.activeWorks ?? [];
                // 只核对打开弹框时绑定的**同一个**执行 ID 仍是当前唯一工作，且与服务端
                // `prioritize` 同口径（`works.len() == 1` 且该工作是以该 ID 为前台的
                // primaryTurn）。A 结束、B 开始 / 目标消失 / 多目标 → 目标已变化：
                // 关闭弹框、零写、队列项保留；绝不把停止/发送改绑到确认时的新回合。
                const stillBound =
                  works.length === 1 &&
                  works[0].kind === "primaryTurn" &&
                  works[0].foregroundExecutionId === priorityPrompt.executionId;
                if (!stillBound) {
                  setPriorityPrompt(null);
                  setLocalQueueError(works.length > 1 ? "target_ambiguous" : "stop_target_changed");
                  return;
                }
                runPriority(
                  priorityPrompt.itemId,
                  priorityPrompt.version,
                  priorityPrompt.executionId
                );
              }}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.localQueuePriorityConfirm")}
            </button>
            <button
              type="button"
              data-testid="zcode-priority-cancel"
              onClick={() => setPriorityPrompt(null)}
              className="rounded-lg px-3 py-1.5 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.zcodeControl.localQueuePriorityCancel")}
            </button>
          </div>
        </div>
      )}
      {editPreflight !== null && (
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="zcode-edit-preflight-title"
          data-testid="zcode-edit-preflight-dialog"
          className="mb-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2"
        >
          <p id="zcode-edit-preflight-title" className="text-xs font-medium text-[var(--tx)]">
            {i18n.t("mobile.zcodeControl.localQueueEditConflict")}
          </p>
          <p className="mt-1 text-[11px] leading-4 text-[var(--mut)]">
            {i18n.t("mobile.zcodeControl.localQueueEditPreflightHint")}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <button
              type="button"
              data-testid="zcode-edit-preflight-replace"
              onClick={() => {
                const current = editPreflight;
                setEditPreflight(null);
                if (current !== null)
                  runLocalEdit(current.itemId, current.version, "replace", {
                    text: draftRef.current,
                    attachments: attachmentStamp(),
                  });
              }}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.localQueueEditReplace")}
            </button>
            <button
              type="button"
              data-testid="zcode-edit-preflight-merge"
              onClick={() => {
                const current = editPreflight;
                setEditPreflight(null);
                if (current !== null) runLocalEdit(current.itemId, current.version, "merge");
              }}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.localQueueEditMerge")}
            </button>
            <button
              type="button"
              data-testid="zcode-edit-preflight-cancel"
              onClick={() => setEditPreflight(null)}
              className="rounded-lg px-3 py-1.5 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.zcodeControl.localQueueEditCancel")}
            </button>
          </div>
        </div>
      )}
      {editConflict !== null && (
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="zcode-edit-conflict-title"
          data-testid="zcode-edit-conflict-dialog"
          className="mb-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2"
        >
          <p id="zcode-edit-conflict-title" className="text-xs font-medium text-[var(--tx)]">
            {i18n.t("mobile.zcodeControl.localQueueEditConflict")}
          </p>
          <p className="mt-1 text-[11px] leading-4 whitespace-pre-wrap text-[var(--mut)]">
            {zcodeQueuePreview(editConflict.result.draft.text, 80)}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <button
              type="button"
              data-testid="zcode-edit-conflict-replace"
              onClick={() => applyEditResult(editConflict.result, false)}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.localQueueEditReplace")}
            </button>
            <button
              type="button"
              data-testid="zcode-edit-conflict-merge"
              onClick={() => applyEditResult(editConflict.result, true)}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.localQueueEditMerge")}
            </button>
            <button
              type="button"
              data-testid="zcode-edit-conflict-cancel"
              onClick={handleEditConflictCancel}
              className="rounded-lg px-3 py-1.5 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.zcodeControl.localQueueEditCancel")}
            </button>
          </div>
        </div>
      )}
      {/* 官方输入队列（W4）：默认一行（数量 + 暂停 + 恢复运行），点开才列条目。
          每行「序号 → 20 字素预览 → 引导/修改/撤回」；所有写动作只传官方 inputId，
          由本面板负责生成信封、验证新鲜队列与安全降级。未知/空队列不占位。 */}
      <ZcodeQueuePanel
        queue={session?.queue}
        canWrite={queueWritable}
        writeBusy={busy}
        queueEditAllowed={queueEditAllowed}
        queueResumeAllowed={queueResumeAllowed}
        busyItemId={queueBusyItemId}
        busyResume={queueBusyResume}
        resumeConfirmed={resumeConfirmed}
        onEditToDraft={handleQueueEdit}
        onDelete={handleQueueDelete}
        onMove={handleQueueMove}
        onResume={handleQueueResume}
      />
      {/* 队列动作结果：状态以新鲜队列为准；项目消失不证明删除因果。 */}
      {queueNotice !== null && (
        <p
          data-testid="zcode-queue-notice"
          data-state={queueNotice.state}
          data-reason-code={queueNotice.state === "error" ? queueNotice.reason : undefined}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {queueNotice.state === "error"
            ? zcodeReasonText(queueNotice.reason)
            : i18n.t(
                queueNotice.state === "not-queued"
                  ? "mobile.zcodeControl.queueEditRemovalUncertain"
                  : queueNotice.state === "stale"
                    ? "mobile.zcodeControl.queueItemStillQueued"
                    : queueNotice.state === "unchanged"
                      ? "mobile.zcodeControl.queueUnchanged"
                      : "mobile.zcodeControl.queueResultUncertain"
              )}
        </p>
      )}
      {(queueNotice?.state === "uncertain" || queueNotice?.state === "not-queued") &&
        queueNotice.original !== undefined && (
          <div className="mb-2 flex flex-wrap items-center gap-2">
            <button
              type="button"
              data-testid="zcode-queue-copy-original"
              onClick={() => void copyOriginal(queueNotice.original ?? "")}
              className="rounded-full border border-[var(--cb)] px-3 py-1 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.queueCopyOriginal")}
            </button>
            {copyDone && (
              <span data-testid="zcode-queue-copied" className="text-xs text-[var(--mut)]">
                {i18n.t("mobile.zcodeControl.queueCopied")}
              </span>
            )}
          </div>
        )}
      {/* 剪贴板不可用时的人工兜底：全文只读，供手动选择复制（不自动发送）。 */}
      {copyFallback !== null && (
        <textarea
          data-testid="zcode-queue-copy-fallback"
          aria-label={i18n.t("mobile.zcodeControl.queueCopyOriginal")}
          readOnly
          value={copyFallback}
          rows={3}
          className="mb-2 w-full resize-none rounded-lg border border-[var(--cb)] px-2 py-1 text-xs text-[var(--tx)]"
        />
      )}
      {/* ==== 单行紧凑工具栏（R4/U2）====
          「打开官方页面」+ 模型 + 思考强度 三者同一容器、同一行；行为与协议
          零变化（openOfficial 只开已保存链接，模型/档位仍发同形状 selection）。
          布局裁决（计划 §1）：
          - 360px/100% 字号：保持一行（模型 select 可伸缩，长模型名省略显示，
            但全名保留在 title 与 option 原文里，键盘/读屏仍可取全名）；
          - 320px/125% 等极窄场景：允许折到第二行（容器可换行 + 模型 select
            有最小可用宽度），绝不横向溢出、绝不隐藏必要动作；
          - 「打开官方页面」与档位 select 不收缩（shrink-0）：动作不被裁掉。
          禁用原因另起一行放在工具栏下方：长句不参与行内排版。 */}
      {(officialUrl !== null || selection !== null) && (
        <div
          data-testid="zcode-control-toolbar"
          data-layout="single-row"
          data-max-rows="2"
          className="mb-2 flex flex-wrap items-center gap-x-2 gap-y-1"
        >
          {/* A5 显式辅助入口：只打开**已保存**的官方链接（挂载不自动外跳、不代理点击）。 */}
          {officialUrl !== null && (
            <button
              type="button"
              data-testid="zcode-open-official"
              onClick={openOfficial}
              className="shrink-0 rounded-full border border-[var(--cb)] px-2 py-1 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.composer.zcodeOpenOfficial")}
            </button>
          )}
          {selection !== null && (
            <>
              {providerGroups.length > 0 && (
                <select
                  data-testid="zcode-provider-select"
                  aria-label={i18n.t("mobile.zcodeControl.providerAria")}
                  value={activeProviderId}
                  disabled={!selectionEnabled}
                  onChange={(e) => handleProviderChange(e.target.value)}
                  className="max-w-[45%] shrink-0 rounded-lg border border-[var(--cb)] px-2 py-1 text-sm text-[var(--tx)] disabled:opacity-40"
                >
                  {providerGroups.map((group) => (
                    <option key={group.providerId} value={group.providerId}>
                      {group.label}
                    </option>
                  ))}
                </select>
              )}
              {/* 模型 select：可伸缩 + 省略显示长名；title 保留全名（可访问全名）。
                  不用 truncate 类：原生 select 上的 overflow-hidden 会连下拉箭头一起
                  裁掉（Chrome 实测），浏览器的文本裁剪已足够，长名靠 title + option
                  原文取全。 */}
              <select
                data-testid="zcode-model-select"
                aria-label={i18n.t("mobile.zcodeControl.modelAria")}
                title={currentChoice?.modelId ?? selection.model}
                value={currentChoice?.modelId ?? ""}
                disabled={!selectionEnabled || activeModels.length === 0}
                onChange={(e) => handleModelChange(e.target.value)}
                className="max-w-full min-w-[4rem] flex-1 rounded-lg border border-[var(--cb)] px-2 py-1 text-sm text-[var(--tx)] disabled:opacity-40"
              >
                {activeModels.map((choice) => (
                  <option key={choice.modelId} value={choice.modelId}>
                    {choice.modelId}
                  </option>
                ))}
              </select>
              {/* 档位 select：内容短，固定不收缩（长档位名靠 title 兜底）。 */}
              <select
                data-testid="zcode-thought-select"
                aria-label={i18n.t("mobile.zcodeControl.thoughtAria")}
                title={currentThought}
                value={currentThought}
                disabled={!selectionEnabled}
                onChange={(e) => handleThoughtChange(e.target.value)}
                className="max-w-[45%] shrink-0 rounded-lg border border-[var(--cb)] px-2 py-1 text-sm text-[var(--tx)] disabled:opacity-40"
              >
                {(currentChoice?.thoughtLevels ?? []).map((level) => (
                  <option key={level} value={level}>
                    {level}
                  </option>
                ))}
              </select>
              {/* 确认修改（2026-11-04 用户裁决）：下拉只改本地待选，显式确认才提交
                  配置变更——生效时间点一目了然，弱网失败时待选保留、可直接重试。 */}
              <button
                type="button"
                data-testid="zcode-selection-apply"
                disabled={!selectionEnabled || !selectionDirty}
                onClick={applySelection}
                title={i18n.t("mobile.zcodeControl.selectionApply")}
                className="shrink-0 rounded-full border border-[var(--cb)] px-2 py-1 text-xs text-[var(--tx)] disabled:opacity-40"
              >
                {i18n.t("mobile.zcodeControl.selectionApply")}
              </button>
            </>
          )}
        </div>
      )}
      {selection !== null && !selectionEnabled && (
        <p
          data-testid="zcode-selection-reason"
          data-reason-code={selectionReason}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {zcodeReasonText(selectionReason)}
        </p>
      )}
      {modeView !== null && (
        <div
          data-testid="zcode-mode-bar"
          className="mb-2 flex flex-wrap items-center gap-2 text-xs text-[var(--tx)]"
        >
          <span className="text-[11px] text-[var(--mut)]">
            {i18n.t("mobile.zcodeControl.modeAria")}
          </span>
          <span data-testid="zcode-mode-current" data-mode={effectiveMode ?? "unknown"}>
            {effectiveMode === null
              ? i18n.t("mobile.zcodeControl.modeReason")
              : i18n.t(modeLabels[effectiveMode])}
          </span>
          <select
            data-testid="zcode-mode-select"
            aria-label={i18n.t("mobile.zcodeControl.modeAria")}
            value={pendingMode}
            disabled={!modeEnabled}
            onChange={(e) => setPendingMode(e.target.value as CollaborationMode | "")}
            className="rounded-lg border border-[var(--cb)] px-2 py-1 text-xs text-[var(--tx)] disabled:opacity-40"
          >
            {pendingMode === "" && <option value="">—</option>}
            {(["plan", "build", "guarded", "yolo"] as const).map((mode) => (
              <option key={mode} value={mode}>
                {i18n.t(modeLabels[mode])}
              </option>
            ))}
            {effectiveMode === "edit" && (
              <option value="edit" disabled>
                {i18n.t(modeLabels.edit)}
              </option>
            )}
          </select>
          <button
            type="button"
            data-testid="zcode-mode-apply"
            disabled={!modeEnabled || pendingMode === "" || pendingMode === effectiveMode}
            onClick={applyMode}
            className="rounded-full border border-[var(--cb)] px-2 py-1 text-xs text-[var(--tx)] disabled:opacity-40"
          >
            {i18n.t("mobile.zcodeControl.modeApply")}
          </button>
          {!modeEnabled && modeView !== null && (
            <span
              data-testid="zcode-mode-reason"
              data-reason-code={session?.capabilities.mode?.reasonCode ?? "not_ready"}
              className="text-[11px] text-[var(--mut)]"
            >
              {zcodeReasonText(session?.capabilities.mode?.reasonCode ?? "not_ready")}
            </span>
          )}
        </div>
      )}
      {modeConfirmOpen && (
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="zcode-mode-confirm-title"
          data-testid="zcode-mode-confirm-dialog"
          className="mb-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2"
        >
          <p id="zcode-mode-confirm-title" className="text-xs font-medium text-[var(--tx)]">
            {i18n.t("mobile.zcodeControl.modeConfirmTitle")}
          </p>
          <p className="mt-1 text-[11px] leading-4 text-[var(--mut)]">
            {i18n.t("mobile.zcodeControl.modeConfirmHint")}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <button
              type="button"
              data-testid="zcode-mode-confirm"
              onClick={() => {
                setModeConfirmOpen(false);
                submitMode("yolo");
              }}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.modeConfirm")}
            </button>
            <button
              type="button"
              data-testid="zcode-mode-cancel"
              onClick={() => {
                setModeConfirmOpen(false);
                setPendingMode(effectiveMode ?? "");
              }}
              className="rounded-lg px-3 py-1.5 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.zcodeControl.modeCancel")}
            </button>
          </div>
        </div>
      )}
      {attachments.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {attachments.map((a) => (
            <span
              key={a.id}
              data-testid="zcode-attachment"
              data-status={a.status}
              title={a.error ?? a.path ?? undefined}
              className="max-w-full truncate rounded-md border border-[var(--cb)] px-2 py-1 text-xs text-[var(--tx)]"
            >
              {a.isImage ? "🖼" : "📎"} {a.name}
              {a.status === "uploading" && (
                <span className="ml-1 text-[var(--mut)]">
                  {typeof a.loaded === "number"
                    ? ` ${a.loaded}${a.total ? `/${a.total}` : ""}B`
                    : ""}
                </span>
              )}
              {a.status === "failed" && a.error && (
                <span className="ml-1 text-red-500">{a.error}</span>
              )}
              <button
                type="button"
                data-testid="zcode-attachment-remove"
                aria-label={i18n.t("mobile.zcodeControl.removeAttachment")}
                onClick={() => removeZcodeAttachment(a.id)}
                className="ml-1 text-[var(--mut)]"
              >
                ×
              </button>
            </span>
          ))}
        </div>
      )}
      {attachNotice !== null && (
        <p data-testid="zcode-attach-notice" className="text-xs text-amber-500">
          {i18n.t(
            attachNotice === "uploading"
              ? "mobile.zcodeControl.attachBlockedUploading"
              : "mobile.zcodeControl.attachBlockedFailed"
          )}
        </p>
      )}
      {((pendingSend?.pairingEpoch === pairingEpoch && pendingSend.phase === "unknown") ||
        unboundUnknownTargets.has(attachmentTargetKey)) && (
        <p
          role="status"
          data-testid="zcode-send-pending"
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {i18n.t("mobile.composer.codexUntracked")}
        </p>
      )}
      <textarea
        ref={draftInputRef}
        data-testid="zcode-draft"
        aria-label={i18n.t("mobile.zcodeControl.draftAria")}
        value={draft}
        rows={2}
        onChange={(e) => updateDraft(e.target.value)}
        onPaste={handleZcodePaste}
        onDragOver={(e) => {
          if (!Array.from(e.dataTransfer.types).includes("Files")) return;
          e.preventDefault();
          e.dataTransfer.dropEffect = canAddAttachment ? "copy" : "none";
        }}
        onDrop={(e) => {
          const files = Array.from(e.dataTransfer.files);
          if (files.length === 0) return;
          e.preventDefault();
          if (canAddAttachment) addZcodeFiles(files);
        }}
        placeholder={i18n.t("mobile.zcodeControl.draftPlaceholder")}
        className="min-h-0 w-full resize-none rounded-lg border border-[var(--cb)] px-3 py-2 text-sm text-[var(--tx)] placeholder:text-[var(--mut)] focus:ring-2 focus:ring-[var(--btnp)] focus:outline-none"
      />
      <div
        data-testid="zcode-composer-toolbar"
        className="composer-toolbar mt-1 flex items-center gap-2"
      >
        {/* C11：附件入口与 MessageComposer 同规则——偏好开启才渲染；原「?」说明
            已移到首页齿轮的远程设置常显，这里不再挂第二份。 */}
        {canAddAttachment && (
          <span className="flex shrink-0 items-center">
            <input
              key={attachmentPicker}
              ref={attachInputRef}
              data-testid="zcode-attachment-input"
              type="file"
              multiple
              className="hidden"
              onChange={(e) => {
                const files = Array.from(e.target.files ?? []);
                e.target.value = "";
                const owner = attachmentPickerOwnerRef.current;
                if (
                  owner === null ||
                  owner.picker !== attachmentPicker ||
                  owner.owner !== uploadOwnerRef.current
                )
                  return;
                attachmentPickerOwnerRef.current = null;
                if (files.length > 0) addZcodeFiles(files);
              }}
            />
            <button
              type="button"
              data-testid="zcode-attach"
              aria-label={i18n.t("mobile.zcodeControl.attachAria")}
              onClick={() => {
                const picker = attachmentPicker + 1;
                attachmentPickerOwnerRef.current = { owner: uploadOwnerRef.current, picker };
                flushSync(() => setAttachmentPicker(picker));
                attachInputRef.current?.click();
              }}
              className="ui-button composer-attachment-button"
            >
              <Plus size={20} aria-hidden="true" />
            </button>
          </span>
        )}
        <SessionOptionsSlot
          sessionId={sessionId}
          toolLabel="ZCode"
          sessionLabel={sessionLabel ?? sessionId}
          options={zcodeOptionProjection}
          busy={submitting}
          onApply={applyZcodeOptions}
          onRecheck={async () => (await refresh()) !== null}
          optionsForDraft={(draft) =>
            projectZcodeOptions(selection, { ...zcodeOptionContext, draft })
          }
          reduceDraft={(currentDraft, key, value) =>
            selection === null
              ? { draft: { ...currentDraft, [key]: value }, notice: null }
              : reduceZcodeDraft(selection, currentDraft, key, value)
          }
        />
        <span className="ml-auto flex shrink-0 items-center gap-2">
          {/* T11：唯一主位（发送／打断共用）——图标、标签、可访问名称与回调由
              ComposerPrimaryAction 按 kind 同步；zcode-send 锚点保持不变。 */}
          <ComposerPrimaryAction
            action={primaryView}
            onSend={() => void handlePrimaryAction()}
            onStop={() => void handlePrimaryAction()}
            sendBusy={submitting}
            stopBusy={submitting}
            testId="zcode-send"
            sendLabel={i18n.t("mobile.zcodeControl.send")}
            sendingLabel={i18n.t("mobile.zcodeControl.sending")}
            stopLabel={i18n.t("mobile.zcodeControl.interrupt")}
            stoppingLabel={i18n.t("mobile.zcodeControl.interrupt")}
          />
        </span>
      </div>
      {/* 主按钮旁的说明（删除独立打断行后，原因不再消失）：
          - `zcode-send-reason`：冻结码原因（为什么不发/不打断）；
          - `zcode-primary-stop-hint`：打断位说明（运行中 → 此按钮将打断当前回合）。 */}
      {primaryReason !== null && (
        <p
          data-testid="zcode-send-reason"
          data-reason-code={primaryReason}
          className="mt-1 text-xs text-[var(--mut)]"
        >
          {zcodeReasonText(primaryReason)}
        </p>
      )}
      {primaryAction === "stop" && (
        <p data-testid="zcode-primary-stop-hint" className="mt-1 text-xs text-[var(--mut)]">
          {i18n.t("mobile.zcodeControl.primaryStopHint")}
        </p>
      )}
      {heldQueueChanged && (
        <p data-testid="zcode-held-queue-stale" className="mt-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.zcodeControl.heldQueueChanged")}
        </p>
      )}
      {heldQueuePrompt && (
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="zcode-held-queue-title"
          data-testid="zcode-held-queue-dialog"
          className="mt-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2"
        >
          <p id="zcode-held-queue-title" className="text-xs font-medium text-[var(--tx)]">
            {i18n.t("mobile.zcodeControl.heldQueueTitle")}
          </p>
          <p className="mt-1 text-[11px] leading-4 text-[var(--mut)]">
            {i18n.t("mobile.zcodeControl.heldQueueHint")}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <button
              ref={heldQueueKeepRef}
              type="button"
              data-testid="zcode-held-queue-keep"
              onClick={() => confirmHeldQueue("keepQueueAndSend")}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.heldQueueKeep")}
            </button>
            <button
              type="button"
              data-testid="zcode-held-queue-clear"
              onClick={() => confirmHeldQueue("clearQueueAndSend")}
              className="rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--tx)]"
            >
              {i18n.t("mobile.zcodeControl.heldQueueClear")}
            </button>
            <button
              type="button"
              data-testid="zcode-held-queue-cancel"
              onClick={() => {
                heldQueueSequenceRef.current += 1;
                setHeldQueuePrompt(false);
                setHeldQueueChanged(false);
              }}
              className="rounded-lg px-3 py-1.5 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.zcodeControl.heldQueueCancel")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
