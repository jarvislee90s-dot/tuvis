import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { formatInvokeError } from "@/lib/invokeError";
import i18n from "@/i18n";
import { toneTokens } from "./InteractiveCard";
import {
  ApiError,
  classifyTerminalModeWriteError,
  appFormPendingCopy,
  macosReadOnlyCopy,
  currentConfirmedHostId,
  fetchSessionMode,
  sessionModeSwitch,
  modeRecheckPolicy,
  modeRecheckSatisfied,
  isAuthoritativeModeObservation,
  type MamMode,
  type ModeGroupId,
  type ModeGroupView,
  type SessionModeTargetIdentity,
  type SessionModeView,
} from "./api";
import { currentPairingEpoch, isPairingEpochCurrent, subscribePairingEpoch } from "./pairing-epoch";
import {
  TERMINAL_MODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  beginSessionOptionRead,
  finishSessionOptionOperation,
  isSessionOptionOperationBusy,
  sessionOptionNeedsRecheck,
  sessionOptionRecheckFields,
  sessionOptionRecheckRevision,
  sessionOptionRecheckTargets,
  sessionOptionRecheckPolicy,
  sessionOptionRecheckRelativeFrom,
  sessionOptionTargetKey,
  setSessionOptionNeedsRecheck,
  sessionOptionOperationRevision,
  sessionOptionOperationStoreRevision,
  shouldAcceptSessionOptionRead,
  subscribeSessionOptionOperations,
} from "./session-option-operations";

/** 模式栏（批次丙 T6；批次丁 T4 扩二维与回读全开）。
 *
 * 数据源 GET /session-mode。**丁T4 起后端下发结构表**（§2.6 规格表）：
 * - 二维家（codex/kimi）→ `structure="twoAxis"`，`groups` = [模式组, 权限组]，
 *   两组各自显示当前档 + 各自的按钮；
 * - 单轴家（claude/opencode）→ `structure="singleAxis"`，`groups` = [模式轴]，
 *   渲染「切换」钮 + 当前模式回显；
 * - 旧后端（无 `structure`/`groups`）→ **回落**到「单轴渲染 + 顶层 current」，
 *   调用 POST 时不带 `group`（后端按 target 归组）。
 *
 * **降级语义（T6 红线 4 + 裁5：不假装成功）**：
 * - `switchKind === "unsupported"` → 不渲染（该工具无实测切换机制）；
 * - 某组 `current === null` → 该组显示「模式未知」+「请人工核对终端」；
 * - 切档回执 `verified === false` → 显示后端下发的 `hint`（含「人工核对」语义），
 *   **不声称已切到目标档**。
 *
 * **裁7（codex 退役旧档不作可选）**：`groups[].tiers[]` 里 `selectable=false` 的档
 * 不渲染为可点按钮；`groups[].legacy[]`（untrusted/on-failure）**不渲染**（2026-10-10
 * 二版用户指令：chips 高亮已承载全部状态信息，退役说明行纯文本已删——后端仍下发，
 * 前端不消费）。
 */
/** F09 修复轮 4：ModeBar 最近一次切档回执（成功/失败都上报）。
 *  旧条被 composer 工具带接管而卸载后，父层仍可在 status-row 保留该文本。 */
export interface ModeBarReceipt {
  kind: "ok" | "error";
  text: string;
  /** 真实写操作身份：相同文案的两次成功不得被文本去重。 */
  operationId: number;
}

export default function ModeBar({
  session,
  onReceiptChange,
  onBusyChange,
}: {
  /** `agentType`/`pid` = 会话来源已有证据（SessionDetail 传完整 Session）；缺省时
   *  身份键仍显式下发空值，由后端 fail-closed（无证零写），绝不回落裸 SID。 */
  session: { id: string; agentType?: string; pid?: number };
  /** 最近一次切档回执/错误（父层会话级保留；null 等价「无回执」，本组件不清旧值）。 */
  onReceiptChange?: (receipt: ModeBarReceipt | null) => void;
  /** 切档是否在途（旧条卸载后仍会收到 false，父层据此收起「切换中」提示）。 */
  onBusyChange?: (busy: boolean) => void;
}) {
  const [view, setView] = useState<SessionModeView | null>(null);
  const [viewSession, setViewSession] = useState(session.id);
  const [viewEpoch, setViewEpoch] = useState(currentPairingEpoch);
  const pairingEpoch = useSyncExternalStore(
    subscribePairingEpoch,
    currentPairingEpoch,
    currentPairingEpoch
  );
  const [ready, setReady] = useState(false);
  const [busyOwner, setBusyOwner] = useState<{
    id: number;
    epoch: number;
    sessionId: string;
  } | null>(null);
  const [rechecking, setRechecking] = useState(false);
  const readSequenceRef = useRef(0);
  const sessionRef = useRef(session.id);
  useLayoutEffect(() => {
    sessionRef.current = session.id;
    readSequenceRef.current += 1;
    setRechecking(false);
  }, [session.id, pairingEpoch]);
  const [error, setError] = useState<string | null>(null);
  /** 切档回执提示（成功后展示；verified=false 时是人工核对提示） */
  const [receipt, setReceipt] = useState<string | null>(null);
  /**
   * **C08 冻结视图身份**：视图、点击、GET、锁 revision、字段目标共用载入该视图时的
   * 身份（host+tool+pid）。同 SID 换工具/pid 立即作废旧视图与读票；迟到响应丢弃。
   */
  const [viewIdentity, setViewIdentity] = useState<SessionModeTargetIdentity | null>(null);
  useSyncExternalStore(
    subscribeSessionOptionOperations,
    sessionOptionOperationStoreRevision,
    sessionOptionOperationStoreRevision
  );
  const sharedBusy = isSessionOptionOperationBusy(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
  /** 终端配置写入口的冻结目标身份：与 Sheet 同一语义（host + 工具 + 实例 pid）。
   *  缺证（host/tool 为空）时仍显式下发，由后端拒绝——绝不发裸 SID。 */
  const targetIdentity = (): SessionModeTargetIdentity => ({
    expectedHostId: currentConfirmedHostId(),
    agentType: session.agentType ?? "",
    expectedPid: session.pid,
  });
  const targetKey = sessionOptionTargetKey({
    agentType: session.agentType,
    pid: session.pid,
  });
  const currentTargetKeyRef = useRef(targetKey);
  useLayoutEffect(() => {
    currentTargetKeyRef.current = targetKey;
  }, [targetKey]);
  const viewTargetKey =
    viewIdentity === null
      ? null
      : sessionOptionTargetKey({
          agentType: viewIdentity.agentType,
          pid: viewIdentity.expectedPid,
        });
  // 同 SID 换工具/实例：立即作废旧视图与在途读票（迟到响应由 sequence 丢弃）。
  useLayoutEffect(() => {
    if (viewTargetKey !== null && viewTargetKey !== targetKey) {
      readSequenceRef.current += 1;
      setView(null);
      setReady(false);
      setViewIdentity(null);
      setRechecking(false);
    }
  }, [targetKey, viewTargetKey]);
  const needsRecheck = sessionOptionNeedsRecheck(
    session.id,
    TERMINAL_MODE_OPERATION_CHANNEL,
    targetKey
  );

  const recheck = async () => {
    const epoch = currentPairingEpoch();
    const requestSession = session.id;
    const sequence = ++readSequenceRef.current;
    const channel = TERMINAL_MODE_OPERATION_CHANNEL;
    // 核对只用**原视图/原锁**的身份与目标键；当前 props 换目标时不拿新身份去清旧锁。
    const identity = viewIdentity ?? targetIdentity();
    const recheckTargetKey = viewTargetKey ?? targetKey;
    if (isSessionOptionOperationBusy(session.id, channel)) return;
    const revision = sessionOptionRecheckRevision(session.id, channel, recheckTargetKey);
    const operationRevision = sessionOptionOperationRevision(session.id, channel);
    const fields = sessionOptionRecheckFields(session.id, channel, recheckTargetKey);
    const targets = sessionOptionRecheckTargets(session.id, channel, recheckTargetKey);
    const relativeFrom = sessionOptionRecheckRelativeFrom(session.id, channel, recheckTargetKey);
    const ticket = beginSessionOptionRead(session.id, channel);
    setRechecking(true);
    try {
      const next = await fetchSessionMode(session.id, identity);
      if (
        sessionRef.current !== requestSession ||
        sequence !== readSequenceRef.current ||
        !isPairingEpochCurrent(epoch) ||
        currentTargetKeyRef.current !== recheckTargetKey ||
        isSessionOptionOperationBusy(session.id, channel) ||
        sessionOptionOperationRevision(session.id, channel) !== operationRevision ||
        !shouldAcceptSessionOptionRead(ticket)
      )
        return;
      const groups = modeGroups(next);
      // **C08**：待核对字段必须逐字段比对本次提交目标，且来源只能是屏读；
      // 「读到某个非空值」或「上次切换记忆」都不能解锁。
      // **三种核对策略共用**（P1 复审）：committed 命中目标档；uncommitted 读到
      // 任何权威非 null（原档即恢复）；unknown 必须有基线且已离开基线。
      const policy = sessionOptionRecheckPolicy(session.id, channel, recheckTargetKey);
      const fieldsVerified = fields.every((key) => {
        const group = next.groups?.find((candidate) => candidate.id === key);
        if (group === undefined) return false;
        if (group.currentSource === "memory" || group.currentSource === "null") return false;
        return modeRecheckSatisfied(policy, group.current, targets[key], relativeFrom[key]);
      });
      if (groups.length === 0 || groups.some((group) => group.current === null) || !fieldsVerified)
        return;
      setView(next);
      setViewSession(requestSession);
      setViewEpoch(epoch);
      setViewIdentity(identity);
      setReady(true);
      setSessionOptionNeedsRecheck(
        session.id,
        channel,
        epoch,
        false,
        revision,
        [],
        {},
        recheckTargetKey
      );
    } catch {
      // 读取失败时保留待核对锁，可再次尝试。
    } finally {
      if (sessionRef.current === requestSession && sequence === readSequenceRef.current)
        setRechecking(false);
    }
  };

  useEffect(() => {
    let alive = true;
    const sequence = ++readSequenceRef.current;
    const epoch = currentPairingEpoch();
    const identity = targetIdentity();
    const identityKey = targetKey;
    const ticket = beginSessionOptionRead(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
    fetchSessionMode(session.id, identity)
      .then((v) => {
        if (
          alive &&
          sequence === readSequenceRef.current &&
          currentTargetKeyRef.current === identityKey &&
          isPairingEpochCurrent(epoch) &&
          shouldAcceptSessionOptionRead(ticket)
        ) {
          setView(v);
          setViewSession(session.id);
          setViewEpoch(epoch);
          setViewIdentity(identity);
        }
      })
      .catch(() => {
        /* 拉取失败静默自隐（approve/question 同惯例） */
      })
      .finally(() => {
        if (
          alive &&
          sequence === readSequenceRef.current &&
          isPairingEpochCurrent(epoch) &&
          currentTargetKeyRef.current === identityKey
        )
          setReady(true);
      });
    return () => {
      alive = false;
    };
  }, [session.id, pairingEpoch, targetKey]);

  // 后端是否下发了结构表（旧后端没有 → 前端合成的单轴视图，POST 不带 `group`）。
  // 抽成**布尔**再进依赖数组：直接依赖 `view?.groups` 会让 useCallback 的依赖
  // 每次渲染都变（数组字面量），等于没 memo（eslint react-hooks 会点名）
  const hasServerGroups = view?.groups !== undefined;

  const handleSwitch = useCallback(
    async (target: MamMode, group?: ModeGroupId) => {
      const pairingEpochAtStart = currentPairingEpoch();
      // **冻结视图身份**：点击、锁查、GET、POST 全部用载入该视图的身份/目标键；
      // props 已换目标（视图待作废）时拒绝写入。
      if (viewIdentity === null || viewTargetKey === null || viewTargetKey !== targetKey) return;
      const switchTargetKey = viewTargetKey;
      const switchIdentity = viewIdentity;
      if (
        !isPairingEpochCurrent(viewEpoch) ||
        currentTargetKeyRef.current !== switchTargetKey ||
        sessionOptionNeedsRecheck(session.id, TERMINAL_MODE_OPERATION_CHANNEL, switchTargetKey)
      )
        return;
      const operation = beginSessionOptionOperation(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
      if (operation === null) return;
      setBusyOwner({ id: operation.id, epoch: pairingEpochAtStart, sessionId: session.id });
      onBusyChange?.(true);
      setError(null);
      setReceipt(null);
      // F09 修复轮 4：回执直接上报（不走 effect）——旧条可能在本 POST 返回前被
      // composer 工具带接管卸载，effect 不会再有机会跑；父层会话级状态仍能收到。
      const reportError = (text: string) => {
        setError(text);
        onReceiptChange?.({ kind: "error", text, operationId: operation.id });
      };
      const reportReceipt = (text: string, kind: "ok" | "error") => {
        setReceipt(text);
        onReceiptChange?.({ kind, text, operationId: operation.id });
      };
      // 旧后端没有结构表时不发送合成的 group。
      const g = hasServerGroups ? group : undefined;
      const groupKey: ModeGroupId = g ?? "mode";
      const activeGroup = view ? modeGroups(view).find((item) => item.id === groupKey) : undefined;
      const relative = activeGroup?.step === true;
      const lockTargets = relative ? {} : { [groupKey]: target };
      // 相对 step 的基线必须取**权威**当前档：旧后端无 `currentSource` 字段
      // （undefined = 权威，同 `isAuthoritativeModeObservation`），不得因为字段
      // 缺失就把基线记成 null——那会让 unknown 策略在登记时就没有基线可用。
      const relativeFrom = relative
        ? {
            [groupKey]:
              activeGroup !== undefined && isAuthoritativeModeObservation(activeGroup.currentSource)
                ? activeGroup.current
                : null,
          }
        : {};
      // **P1 复审（无基线不发键）**：step 是相对动作，落点由「操作前是哪一档」决定。
      // 当前档未知（无权威基线）时若 POST 响应丢失，锁既无目标档也无基线——
      // 之后任何屏读都无法证明本次动作的落点，用户只能永久困在锁里，或被迫
      // 接受「读到任意档就放行」的误重发口径。因此在发键**之前**拒绝：
      // 不发键、不留锁，并给出明确的终端人工路径（当前档读回后即可正常操作）。
      // 注：`setBusyOwner(null)` 用函数式条件清理，避免误清新 owner。
      if (relative && relativeFrom[groupKey] === null) {
        finishSessionOptionOperation(operation);
        setBusyOwner((current) => (current?.id === operation.id ? null : current));
        if (sessionRef.current === session.id) onBusyChange?.(false);
        reportError(i18n.t("mobile.mode.unknownCurrentNoBaseline"));
        return;
      }
      try {
        if (!isPairingEpochCurrent(pairingEpochAtStart)) return;
        const res = await sessionModeSwitch(session.id, target, g, switchIdentity);
        if (sessionRef.current !== session.id || !isPairingEpochCurrent(pairingEpochAtStart))
          return;
        if (res.status === "key_sent") {
          if (!res.verified) {
            // 未核实投递 = 可能已写且未确认：登记同一把目标级写锁，Sheet/重挂的
            // 第二入口在核对前不得再写。**策略 unknown**（P1 复审）：投递已发出
            // 但核验不通过，提交状态不明——无基线旧档不得解锁。
            const groupKey: ModeGroupId = g ?? "mode";
            setSessionOptionNeedsRecheck(
              session.id,
              TERMINAL_MODE_OPERATION_CHANNEL,
              pairingEpochAtStart,
              true,
              undefined,
              [groupKey],
              lockTargets,
              switchTargetKey,
              relativeFrom,
              "unknown"
            );
          }
          if (res.verified) {
            // 回读命中：回执 + 重拉一次 GET 刷新显示（**不拿回执字段去改本地状态**：
            // 回执只描述该组那一刻的观测，直接采信会把「屏读快照」当成结构表；
            // 重拉失败则保留原视图——如实，不是把旧值刷成新值）
            // T5（spec §6-T5）：hint **原样透传**——codex toggle 臂命中 = 「已切换
            // （屏读核验命中）」+ 前读申报，不能硬编码「已切换」盖掉后端口径。
            // wire 对位：observed（核验末拍屏读档）有值也不改本地状态——卡面以
            // 重拉 GET 为准。2026-10-10 用户指令后「已在目标档（零投递）」态已
            // 不存在（点切换必然发键），hint 只剩命中/不符/未生效三态。
            reportReceipt(res.hint ?? i18n.t("mobile.mode.switched"), "ok");
            try {
              const sequence = ++readSequenceRef.current;
              const ticket = beginSessionOptionRead(
                session.id,
                TERMINAL_MODE_OPERATION_CHANNEL,
                operation
              );
              const next = await fetchSessionMode(session.id, switchIdentity);
              if (
                sessionRef.current === session.id &&
                isPairingEpochCurrent(pairingEpochAtStart) &&
                sequence === readSequenceRef.current &&
                shouldAcceptSessionOptionRead(ticket)
              ) {
                setView(next);
                setViewSession(session.id);
                setViewEpoch(pairingEpochAtStart);
              }
            } catch {
              /* 回读失败不清回执（切换本身已投递且已核实） */
            }
          } else {
            // 红线 4：不假装成功——原样透出后端 hint（含「预期/实际」或「请人工核对」）。
            // T5：observed 非空且 verified=false 时，后端 hint 已含「屏已切换至 X
            // （预期 Y）」——这里只透传，**不重复拼接** observed 的档名。
            reportReceipt(res.hint ?? i18n.t("mobile.mode.sentVerifyHint"), "error");
          }
        } else {
          const policy = modeRecheckPolicy(res);
          if (policy !== null) {
            const groupKey: ModeGroupId = g ?? "mode";
            // **三种核对策略共用**（P1 复审）：committed 要求命中目标档；
            // uncommitted 只需任何权威非 null 值（原档亦可）；
            // unknown 保存目标 + 操作前基线——无基线旧档不能解锁，但读到本次
            // 目标档（提交确实落地）可解锁；相对动作退为「离开基线」。
            setSessionOptionNeedsRecheck(
              session.id,
              TERMINAL_MODE_OPERATION_CHANNEL,
              pairingEpochAtStart,
              true,
              undefined,
              [groupKey],
              policy === "uncommitted" ? {} : lockTargets,
              switchTargetKey,
              policy === "uncommitted" ? {} : relativeFrom,
              policy
            );
          }
          // 第十轮复审 Important 2：失败回执的**已写阶段**与独立复位警告必须可见
          // （错误码本地化会替换整句，阶段事实不能只靠 error 文案）。
          const stage = res.writtenStage ?? null;
          const base = formatInvokeError(res.error, i18n.t);
          const warning = res.releaseWarning ? `${i18n.t("mobile.mode.releaseWarning")}` : "";
          const stageNote = stage ? i18n.t(`mobile.mode.writtenStage.${stage}`) : "";
          reportError([stageNote, base, warning].filter(Boolean).join("；"));
        }
      } catch (e) {
        if (sessionRef.current !== session.id || !isPairingEpochCurrent(pairingEpochAtStart))
          return;
        if (classifyTerminalModeWriteError(e) === "unknown") {
          const groupKey: ModeGroupId = g ?? "mode";
          // **POST 发出后异常/响应丢失 = 提交状态未知**（P1 复审）：不能落 legacy
          // （legacy 在 null 基线下接受任意非空读数，读到旧档就会解锁并再发一次）。
          // 明确 unknown 策略：命中本次目标档或确认离开操作前基线才解锁。
          setSessionOptionNeedsRecheck(
            session.id,
            TERMINAL_MODE_OPERATION_CHANNEL,
            pairingEpochAtStart,
            true,
            undefined,
            [groupKey],
            lockTargets,
            switchTargetKey,
            relativeFrom,
            "unknown"
          );
        }
        if (e instanceof ApiError) {
          if (e.status === 404 && e.data?.error === "no_session") {
            reportError(i18n.t("mobile.mode.sessionEnded"));
          } else if (e.status === 409 && e.data?.error === "no_mechanism") {
            reportError(i18n.t("mobile.mode.noMechanism"));
          } else if (e.status === 409 && e.data?.error === "blocked_by_dialog") {
            // 丁T3 §2.7 对话框在场红线（裁8/9，问题 5）：控制类注入被拒——后端
            // 屏读见编号选项对话框，切换键/斜杠命令会落进对话框（实机连点 17 次
            // 全变「选第一项」）。文案用后端下发的 reason（单一来源），缺省给同义兜底
            reportError(
              typeof e.data?.reason === "string"
                ? e.data.reason
                : i18n.t("mobile.mode.blockedByDialog")
            );
          } else if (e.status === 409 && e.data?.error === "blocked_by_question") {
            // E3② 待决拦截（硬）：kimi 问答待决时切档注入（含回车）会误选答案——
            // 后端整条拒绝；文案用后端 reason（单一来源）
            reportError(
              typeof e.data?.reason === "string"
                ? e.data.reason
                : i18n.t("mobile.mode.blockedByQuestion")
            );
          } else if (e.status === 409 && e.data?.error === "macos_interaction_read_only") {
            reportError(macosReadOnlyCopy(e));
          } else if (e.status === 409 && e.data?.error === "app_form_pending") {
            // Task 15 止血门（2026-10-12）：codex APP 会话的模式/权限写动作走协议
            // 通道（开发中）——后端在屏读与注入之前整条拒绝。取值逻辑走单点
            // [`appFormPendingCopy`]（reason 优先、常量兜底，与问答/审批侧**同一实现**）。
            // 不消费这条码的话用户只会看到「session-mode/switch 409」这种无意义串
            reportError(appFormPendingCopy(e));
          } else {
            reportError(formatInvokeError(e.message, i18n.t));
          }
        } else {
          reportError(String(e));
        }
      } finally {
        finishSessionOptionOperation(operation);
        setBusyOwner((current) => (current?.id === operation.id ? null : current));
        if (sessionRef.current === session.id && isPairingEpochCurrent(pairingEpochAtStart))
          onBusyChange?.(false);
      }
    },
    [
      session.id,
      session.agentType,
      session.pid,
      hasServerGroups,
      onReceiptChange,
      onBusyChange,
      viewEpoch,
      targetKey,
      viewIdentity,
      viewTargetKey,
      view,
    ]
  );

  // T10：本组件是**状态条**（非「等待用户输入」交互卡，任务书 §2.2 的容器契约
  // 针对 ApproveCard/QuestionCard 两类交互卡），故保留自身的横向布局；但**取色
  // 走统一 token**（InteractiveCard 的 mode 档）——四套界面同一套设计语言
  const t = toneTokens("mode");

  // Task 13（Important 8）：无视图（未就绪 / 拉取失败 / 换会话）与「宿主不支持」
  // 两态共用**同一棵 JSX 树**（外层 div + 提示 span + 重读按钮，节点类型与位置
  // 逐一对应）。首读落地从 pending 切到 unsupported 时 React 因而**复用同一个按钮
  // DOM 节点**：测试/用户在首读前拿到的按钮引用不会变成游离节点，点击仍能触发
  // recheck（C08 核对所有权靠这条入口解锁；节点被替换会静默丢点击，实测已复现）。
  // 文案分开：unsupported = 宿主不支持（终态但可重读恢复）；空视图 = 待核对锁。
  const noView =
    !ready || viewSession !== session.id || viewEpoch !== pairingEpoch || view === null;
  const unsupported = !noView && view.switchKind === "unsupported";
  if (noView || unsupported) {
    if (noView && !needsRecheck) return null;
    return (
      <div
        data-testid="mode-bar"
        data-mode={view?.current ?? "unknown"}
        data-recheck-kind={unsupported ? "unsupported" : "pending"}
        className={`flex flex-wrap items-center gap-2 px-2 py-1 ${t.box}`}
      >
        <span
          data-testid={unsupported ? "mode-unsupported-hint" : "mode-pending-hint"}
          className="text-[11px] text-amber-700 dark:text-amber-400"
        >
          {unsupported ? i18n.t("mobile.mode.unsupportedHint") : ""}
        </span>
        <button
          type="button"
          data-testid="session-options-recheck"
          disabled={rechecking || sharedBusy}
          onClick={() => void recheck()}
        >
          {i18n.t(
            rechecking ? "mobile.sessionOptions.rechecking" : "mobile.sessionOptions.recheck"
          )}
        </button>
      </div>
    );
  }

  const groups = modeGroups(view);

  // 可恢复的「暂时读不到证据」：有切换机制但本轮屏读未命中（顶层 current=null
  // 且所有组 current=null）。此时逐档按钮仍可盲切（既有行为不变），但同时给一个
  // 手动重读入口——用户清掉终端弹框/等屏读恢复后即可一键核对，不必等轮询。
  const evidenceMissing =
    view.current === null && groups.length > 0 && groups.every((group) => group.current === null);
  if (view.writeSupported === false) {
    return (
      <div
        data-testid="mode-bar"
        data-mode={view.current ?? "unknown"}
        className={`flex flex-wrap items-center gap-2 px-2 py-1 ${t.box}`}
      >
        {groups.map((group) => (
          <span
            key={group.id}
            data-testid={`mode-current-${group.id}`}
            className="text-xs font-semibold text-[var(--tx)]"
          >
            {groups.length > 1 ? `${group.label}: ` : ""}
            {group.currentLabel ?? i18n.t("mobile.mode.unknown")}
          </span>
        ))}
        <span
          data-testid="mode-readonly-hint"
          className="text-[11px] text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.errors.macosInteractionReadOnly")}
        </span>
      </div>
    );
  }
  // E3④ 待决置灰：终端问答待决时切档注入（含回车）会被问答框误消费
  // （codex 交默认答案 / kimi 误选推进待决态）→ 全部按钮禁用 + 原因文案。
  // undefined（旧后端）= 未知，不置灰（与后端「无法判定放行」同一取向）
  const questionPending = view.questionPending === true;
  return (
    <div
      data-testid="mode-bar"
      data-mode={view.current ?? "unknown"}
      data-structure={view.structure ?? "legacy"}
      data-question-pending={questionPending ? "true" : "false"}
      data-tone="mode"
      className={`flex flex-wrap items-center gap-x-3 gap-y-1 px-2 py-1 ${t.box}`}
    >
      {groups.map((g) => (
        <ModeGroupRow
          key={g.id}
          group={g}
          showGroupLabel={groups.length > 1}
          busy={
            (busyOwner?.epoch === pairingEpoch && busyOwner.sessionId === session.id) ||
            sharedBusy ||
            needsRecheck ||
            questionPending
          }
          onSwitch={(target) => handleSwitch(target, g.id)}
        />
      ))}
      {(needsRecheck || evidenceMissing) && (
        <>
          {evidenceMissing && !needsRecheck && (
            <span
              data-testid="mode-evidence-missing-hint"
              className="text-[11px] text-amber-700 dark:text-amber-400"
            >
              {i18n.t("mobile.mode.evidenceMissingHint")}
            </span>
          )}
          <button
            type="button"
            data-testid="session-options-recheck"
            disabled={rechecking || sharedBusy}
            onClick={() => void recheck()}
          >
            {i18n.t(
              rechecking ? "mobile.sessionOptions.rechecking" : "mobile.sessionOptions.recheck"
            )}
          </button>
        </>
      )}
      {questionPending && (
        <span
          data-testid="mode-question-pending-hint"
          className="text-[11px] text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.mode.questionPendingHint")}
        </span>
      )}
      {/* F09 修复轮 5：提供 onReceiptChange 时，回执的唯一展示源是父层会话级
          status-row（旧条卸载/重挂都不丢、也不与 SessionDetail 的补显重复）；
          独立使用（无回调）时保持原有内联显示。 */}
      {onReceiptChange === undefined && error !== null && (
        <span data-testid="mode-error" className="text-[11px] text-rose-600 dark:text-rose-400">
          {error}
        </span>
      )}
      {onReceiptChange === undefined && receipt !== null && (
        <span
          data-testid="mode-receipt"
          className="text-[11px] text-emerald-600 dark:text-emerald-400"
        >
          {receipt}
        </span>
      )}
    </div>
  );
}

/** 视图 → 组清单。
 *
 * 丁T4 的结构表来自后端；旧后端（无 `groups`）在此**回落到单轴视图**（用顶层
 * current/readback + switchKind 合成一组）——这样渲染分支只有一套，不会出现
 * 「新老两条渲染路径」的分叉（分叉正是口径漂移的温床）。
 *
 * # 前向兼容的**如实边界**（T4 复评 M1：这不是「零损失」，是**降级**）
 *
 * 回落路径用 `step = switchKind === "shiftTab"` 决定渲染哪条分支，且 `tiers: []`
 * （旧后端不下发档位表，前端无从知道该工具有哪些档、屏显标签叫什么）。后果：
 * - `shiftTab` 的旧后端（claude / opencode，**以及 T4 之前的 kimi**）→ 渲染
 *   「切换模式」钮 + 顶层 current 回显，与旧前端行为一致（**无损失**）；
 * - `slashCommand` 的旧后端（codex）→ 旧前端渲染的是 `plan`/`bypass` **两个逐档按钮**
 *   （`/plan` 与 `/permissions` 两条有命令证据的路），而 `tiers: []` 让新前端**一个
 *   逐档按钮都渲染不出来** —— 只剩回显。**这是功能降级，不是等价兼容。**
 *
 * 为什么接受这个降级而不做「旧后端硬编码一份 codex 档位表」：那份表会立刻成为第二份
 * 真源（§2.6 的规格表 + 后端结构表已经是两份，再加前端硬编码就是三份），而后端升级
 * 到 T4 后它就变成**永不执行的死代码**——本仓既往的口径漂移大多源于这种「过渡期硬
 * 编码」。过渡期的正确做法是**如实告知**：旧后端 + codex 时 ModeBar 只回显不给切换
 * 入口，用户在终端操作或升级后端即可。 */
export function modeGroups(view: SessionModeView): ModeGroupView[] {
  if (view.groups !== undefined && view.groups.length > 0) return view.groups;
  // 旧后端回落：单轴 + 顶层 current。tiers 空（旧后端不下发档位表）——
  // `slashCommand` 的旧后端（codex）因此失去逐档按钮（见上方如实边界）。
  return [
    {
      id: "mode",
      label: i18n.t("mobile.mode.groupMode"),
      step: view.switchKind === "shiftTab",
      readback: view.readback,
      current: view.current,
      currentLabel: view.currentLabel,
      tiers: [],
      legacy: [],
    },
  ];
}

/** 组内档位 chip 的统一外观——模式组（toggle）与权限组（picker）**同款**
 *  （2026-10-10 用户指令「风格统一」三版：不高亮 = 灰底正常字体；高亮 =
 *  **黑色边缘 + 字体加粗**，无底色——与「完全信任」高亮观感一致）。
 *  当前档不压暗（disabled 是「不可点」语义不是置灰，评审 P2-1）；
 *  非当前档 disabled（含问答待决置灰）时降透明度。 */
function chipClass(isCurrent: boolean): string {
  return `rounded-full border px-2 py-0.5 text-[11px] ${
    isCurrent
      ? "border-[var(--tx)] bg-transparent font-semibold text-[var(--tx)]"
      : "border-transparent bg-[var(--cb)] text-[var(--tx)] disabled:opacity-40"
  }`;
}

/** 单组渲染：组标题（仅二维时显示）+ 切换 chips。
 *  E3④：当前档 chip **高亮**（data-current + 反色样式）；问答待决时全组禁用。
 *  2026-09-23 codex 模式切换改造 / **2026-10-10 用户指令改版（二版）**：
 *  - `layout === "toggle"`（codex 模式组）→ **两档 chips 即按钮**：当前档高亮
 *    **不可点**，另一档可点，点击 = 向终端发一次 shift+tab（**无零投递闸**：卡面
 *    档位过期时点按钮也必然动作——这正是「切换不了」的修复面；后端按前读翻转
 *    核验，卡面跟随屏读结果高亮）。档位未知（current=null）时两档都可点——
 *    点哪个都是发一次 shift+tab，落点以屏读为准（用户裁决：屏读必有解，未知态
 *    实际不存在，这里只作纵深防御）；上一版的 [◀▶]「切换模式」按钮已删；
 *  - `layout === "picker"`（codex 权限组）→ **四档 chips 常驻**（只读/默认/自动审批/
 *    完全信任，来自 tiers 里 selectable 档；生效档高亮框选中），点 chip = 走 switch
 *    端点既有 Menu 编排（数字直达 + Full Access 确认框阶段代按）；「完全信任」保留
 *    先武装二次确认条的前端防线；既有「切换权限」picker 入口与「已退役：…」说明行
 *    **已删**（用户指令：四 chips 高亮已承载全部状态信息，二级入口不再保留）；
 *  - 「完全信任」二次确认（2026-09-23 用户裁决，chips 同样遵守）：点完全信任先出
 *    确认条，确认后才发——codex 会连发两次按键（4→1）并代按终端的风险确认框；
 *  - 权限组 current 来源 = **记忆回落**（`currentSource === "memory"`，终审 P1-2：
 *    readback 全开后旧判据 `readback === false` 不可达）时标注「（上次切换）」——
 *    它是 兔维斯 的记忆，不是实时屏读（终端手改会失真，如实声明口径）；屏读来源
 *    （"screen"）是实时权威，不标注。 */

function ModeGroupRow({
  group,
  showGroupLabel,
  busy,
  onSwitch,
}: {
  group: ModeGroupView;
  showGroupLabel: boolean;
  /** E3④：busy 含问答待决置灰（父层合并——待决时全组按钮禁用） */
  busy: boolean;
  onSwitch: (target: MamMode) => void;
}) {
  const currentText = group.currentLabel ?? i18n.t("mobile.mode.unknown");
  const unknown = group.current === null;
  // 完全信任二次确认的待确认态（只在含 bypass 档的权限组用得上）
  const [bypassArmed, setBypassArmed] = useState(false);
  const hasBypass = group.tiers.some((t) => t.mode === "bypass" && t.selectable);
  return (
    <span data-testid={`mode-group-${group.id}`} className="flex flex-wrap items-center gap-2">
      {showGroupLabel && (
        <span
          data-testid={`mode-group-label-${group.id}`}
          className="text-xs font-bold text-[var(--tx)]"
        >
          {group.label}
        </span>
      )}
      {/* 单组（无组标题）时给当前档一个「当前」前缀；二维两行组已有组标题
          （模式/权限），再叠「模式」二字会读成「模式 模式 …」（用户 2026-09-23） */}
      {/* 当前档文本（2026-10-10 用户指令）：toggle/picker 组当前态由 tabs/chips 高亮框
          承载 → 不再渲染文本；其余布局（单轴家无内联指示器）保留文本回显。
          「未知」提示与「（上次切换）」标注保留（如实申报口径不变） */}
      {group.layout !== "toggle" && group.layout !== "picker" && (
        <span
          data-testid={`mode-current-${group.id}`}
          className={`text-xs font-semibold ${
            unknown ? "text-amber-700 dark:text-amber-400" : "text-[var(--tx)]"
          }`}
        >
          {currentText}
        </span>
      )}
      {!unknown && group.id === "permission" && group.currentSource === "memory" && (
        <span
          data-testid={`mode-current-source-${group.id}`}
          className="text-[10px] text-[var(--mut)]"
        >
          {i18n.t("mobile.mode.memorySuffix")}
        </span>
      )}
      {unknown && (
        <span
          data-testid={`mode-unknown-hint-${group.id}`}
          className="text-[11px] text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.mode.unknownHint")}
        </span>
      )}
      {group.layout === "picker" ? (
        // **四档 chips 常驻**（2026-10-10 用户指令）：只读/默认/自动审批/完全信任
        // 直选——生效档（GET current，屏读→记忆→未知三级回落）**高亮框选中**；
        // 点 chip = 走 switch 端点既有 Menu 编排（/permissions → 屏读定位数字 →
        // 发数字 → Full Access 确认框阶段代按）。编号猜测仍不在前端——档位→数字
        // 的映射由后端屏读完成。「切换权限」二级入口已删（二版指令）——Menu 编排
        // 失败时走 mode-error 文案引导，不再保留面板兜底。
        <span className="flex flex-wrap items-center gap-1">
          {group.tiers
            .filter((t) => t.selectable)
            .map((t) => {
              const isCurrent = group.current !== null && group.current === t.mode;
              return (
                <button
                  key={t.mode}
                  type="button"
                  data-testid={`mode-switch-${group.id}-${t.mode}`}
                  data-current={isCurrent ? "true" : "false"}
                  disabled={busy}
                  onClick={() => {
                    if (t.mode === "bypass") {
                      setBypassArmed(true); // 不直接发——等「确认启用」（二次确认防线 chips 同守）
                    } else {
                      onSwitch(t.mode);
                    }
                  }}
                  className={chipClass(isCurrent)}
                >
                  {t.label}
                </button>
              );
            })}
        </span>
      ) : group.layout === "toggle" ? ( // codex 模式组两档 chips 即按钮（2026-10-10 二版指令）：
        // 当前档高亮不可点，另一档可点 = 发一次 shift+tab；**无零投递闸**——卡面
        // 档位过期时点按钮也必然动作，落点由后端屏读核验（前读翻转），卡面跟随
        // 屏读结果高亮。上一版三段 [计划][◀▶][操作] 的「切换模式」按钮已删。
        (() => {
          const labelFor = (m: MamMode): string =>
            group.tiers.find((x) => x.mode === m)?.label ??
            i18n.t(m === "plan" ? "mobile.mode.plan" : "mobile.mode.action");
          return (
            <span className="flex items-center gap-1">
              {(["plan", "default"] as const).map((m) => {
                const isCurrent = group.current === m;
                return (
                  <button
                    key={m}
                    type="button"
                    data-testid={`mode-switch-${group.id}-${m}`}
                    data-current={isCurrent ? "true" : "false"}
                    // 当前档不可点（用户指令：高亮的那档禁用，点另一档=切过去）；
                    // 档位未知时两档都可点（纵深防御，落点以屏读为准）
                    disabled={busy || isCurrent}
                    title={i18n.t("mobile.mode.shiftTabTitle")}
                    onClick={() => onSwitch(m)}
                    className={chipClass(isCurrent)}
                  >
                    {labelFor(m)}
                  </button>
                );
              })}
            </span>
          );
        })()
      ) : group.step ? (
        // 步进轴（claude/opencode）：单钮「切换模式」——shift+tab 一次一档，
        // 目标档由环序决定（后端按实测环序回读核对，前端不假装直达）
        <button
          type="button"
          data-testid={`mode-switch-next-${group.id}`}
          disabled={busy}
          onClick={() => onSwitch("default")}
          className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-[11px] text-[var(--tx)] disabled:opacity-40"
        >
          {i18n.t("mobile.mode.switchNext")}
        </button>
      ) : (
        // 直达轴（模式组/权限组）：逐档按钮。**只渲染 selectable 的档**（裁7 的
        // 退役档根本不进 tiers）。
        // **当前档高亮**（E3④）：`group.current === t.mode` 的按钮反色 + data-current。
        // 「完全信任」特例（2026-09-23 用户裁决）：先武装二次确认条，确认后才发。
        <span className="flex flex-wrap items-center gap-1">
          {group.tiers.map((t) => {
            const isCurrent = group.current !== null && group.current === t.mode;
            return t.selectable ? (
              <button
                key={t.mode}
                type="button"
                data-testid={`mode-switch-${group.id}-${t.mode}`}
                data-current={isCurrent ? "true" : "false"}
                disabled={busy}
                onClick={() => {
                  if (t.mode === "bypass") {
                    setBypassArmed(true); // 不直接发——等「确认启用」
                  } else {
                    onSwitch(t.mode);
                  }
                }}
                className={`rounded-full px-2 py-0.5 text-[11px] disabled:opacity-40 ${
                  isCurrent
                    ? "bg-[var(--cb)] font-semibold text-[var(--tx)]"
                    : "bg-[var(--cb)] text-[var(--tx)]"
                }`}
              >
                {t.label}
              </button>
            ) : (
              // 不可选档：不渲染按钮，只给一句灰字（reason 来自后端，单一来源）
              <span
                key={t.mode}
                data-testid={`mode-tier-disabled-${group.id}-${t.mode}`}
                title={
                  t.reason === "terminal_input_required"
                    ? i18n.t("mobile.question.terminalInputRequired")
                    : (t.reason ?? undefined)
                }
                className="rounded-full border border-dashed border-[var(--cb)]/40 px-2 py-0.5 text-[11px] text-[var(--mut)]"
              >
                {i18n.t("mobile.mode.tierUnavailable", { label: t.label })}
              </span>
            );
          })}
        </span>
      )}
      {group.tiers.some((tier) => tier.reason === "terminal_input_required") && (
        <span
          data-testid={`mode-terminal-input-required-${group.id}`}
          className="text-[11px] text-[var(--mut)]"
        >
          {i18n.t("mobile.question.terminalInputRequired")}
        </span>
      )}
      {/* 裁7 退役旧档说明行已删（2026-10-10 二版用户指令）：chips 高亮已承载全部
          状态信息，「已退役：untrusted / on-failure」纯文本不再渲染（后端仍下发
          legacy 字段，前端不消费——档位表单一真源不变） */}
      {/* 完全信任二次确认条（2026-09-23 用户裁决的前端防线；未确认不发任何请求） */}
      {hasBypass && bypassArmed && (
        <span
          data-testid="mode-bypass-confirm"
          className="flex w-full flex-wrap items-center gap-2 rounded-lg bg-rose-500/10 px-2 py-1 text-[11px] text-rose-700 dark:text-rose-300"
        >
          <span>{i18n.t("mobile.mode.bypassConfirmBody")}</span>
          <button
            type="button"
            data-testid="mode-bypass-confirm-yes"
            disabled={busy}
            onClick={() => {
              setBypassArmed(false);
              onSwitch("bypass");
            }}
            className="rounded-full bg-rose-600 px-2 py-0.5 font-semibold text-white disabled:opacity-40 dark:bg-rose-500"
          >
            {i18n.t("mobile.mode.bypassConfirmYes")}
          </button>
          <button
            type="button"
            data-testid="mode-bypass-confirm-no"
            disabled={busy}
            onClick={() => setBypassArmed(false)}
            className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-[var(--tx)] disabled:opacity-40"
          >
            {i18n.t("mobile.mode.cancel")}
          </button>
        </span>
      )}
    </span>
  );
}
