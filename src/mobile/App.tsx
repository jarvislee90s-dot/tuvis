import { useCallback, useEffect, useRef, useState } from "react";
import { Toaster } from "sonner";
import ArchiveBoard from "./ArchiveBoard";
import ArchiveDetail from "./ArchiveDetail";
import Board from "./Board";
import PairPage from "./PairPage";
import SessionDetail, {
  type SessionComposerDraftMap,
  type SessionEditDraftMap,
  type SessionQueueOnlyMap,
} from "./SessionDetail";
import { fetchPairStatus, type ArchivedSession } from "./api";
import type { Session } from "@/types/session";

/** Session 字段全为原始值（string|number|boolean|null）→ 逐字段浅比较即全等。
 *  T1 活状态流：用于「活会话与本轮数据无变化时复用旧引用」，避免每拍数据都换
 *  selected 对象身份引起详情页无谓重渲染 */
function shallowEqualSession(a: Session, b: Session): boolean {
  const keys = Object.keys(a) as (keyof Session)[];
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((k) => a[k] === b[k]);
}

// 配对状态机（轮询全部由 Board 自持，App 只持状态标记）：
// - null  探测中：首帧即出配对页（沿用 Task 5 不闪白口径），Board 在底下挂载完成首次探测；
//         Board 首拍拉到数据后回调 onPaired（Board 内 ref 保证只发一次）翻转为 true，配对页随即卸载
//         —— 已配对设备（cookie 有效）刷新页面 / 重开 PWA 即由此免重配
// - true  已配对：Board 与详情页二选一显示（M3 Task 8 三态：board / detail；
//         文件预览是 SessionDetail 内部状态，不进 App 路由）
// - false 设备失效：Board 收 403 回调后置 false 并卸载（停轮询），回配对页；
//         重新配对成功 → true → Board 重新挂载恢复轮询
// 注意：网络异常不走 403 通道，Board 内部保数据重试，不会误置 false

/** 草稿代际宿主标识：**每次应用挂载都不同**（含整页刷新/新标签页）。
 *  UIA 未决锚的同代草稿判定必须同时比对它与 revision——刷新后 revision 会从
 *  0 重数，只比数字会把新稿误判成已提交原稿。刷新后草稿本就随内存状态消失，
 *  不需要也不允许用旧代际去清新稿。 */
function newDraftHostEpoch(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  }
}

export default function App() {
  const [paired, setPaired] = useState<boolean | null>(null);
  // T1/T2：已配对但桌面尚未写本机批准身份（Windows UIA 候选）。为 true 时
  // 即使 paired===false 也留在等待页（保留 Cookie/设备身份），只轮询最小状态；
  // 明确吊销才由 onPairingRevoked 清除并回 PIN 表单。
  const [pendingApproval, setPendingApproval] = useState(false);
  // 首次 `/pair/status` 探测期间（状态未知/加载中）不挂载 Board，避免候选设备
  // 在确认待批准前发出 /host、/sessions 等业务请求。只有以下两路会放行 Board：
  // ① status 明确 approved:true（paired 翻 true）；② 旧后端 unsupported（404/
  // 405/空体 403）——回落既有 Board 首拍探测（普通模式原行为，视觉上仍在探测页）。
  // 待批准、吊销与网络异常都不会置位本开关。
  const [boardProbeEnabled, setBoardProbeEnabled] = useState(false);
  // 首次状态查询网络异常/5xx：保持探测页并定时重查 `/pair/status`，不挂业务请求。
  const [probeNetworkError, setProbeNetworkError] = useState(false);
  // 当前查看的会话（board → detail 的唯一路由状态）：null = 看板。
  // T1 活状态流：进入详情时定格的快照经 handleSessionsChanged 按 (agentType,id)
  // 对齐到 Board 既有轮询数据（SSE 跃迁/快照 + 降级 3s 轮询）——停留详情期间
  // status 自动更新（红卡/总结横幅自动切换），无需重进详情
  const [selected, setSelected] = useState<Session | null>(null);
  const [draftHostEpoch, setDraftHostEpoch] = useState(newDraftHostEpoch);
  const [composerDrafts, setComposerDrafts] = useState<SessionComposerDraftMap>({});
  const [editDrafts, setEditDrafts] = useState<SessionEditDraftMap>({});
  // 草稿分区所有者：与 draftHostEpoch 同值。只在「新凭据/明确吊销」换代时一起改，
  // 同 Cookie 恢复批准保持原值——否则 Composer 的草稿版本门会把原动作判成旧宿主。
  const pairingEpochRef = useRef(draftHostEpoch);
  // 在飞 /pair/status 的序号：每次配对状态跃迁都递增，迟到响应按序号丢弃。
  // 与草稿所有者解耦——同 Cookie 恢复只需让旧状态请求失效，不必换代草稿。
  const pairStatusSeqRef = useRef(0);
  const setPairedEditDrafts = useCallback(
    (update: import("react").SetStateAction<SessionEditDraftMap>) => {
      if (pairingEpochRef.current !== draftHostEpoch) return;
      setEditDrafts((current) =>
        pairingEpochRef.current === draftHostEpoch
          ? typeof update === "function"
            ? update(current)
            : update
          : current
      );
    },
    [draftHostEpoch, setEditDrafts]
  );
  // Task3：「修改」取回稿的只入队约束与草稿同层持有——返回看板再进入同一会话时
  // 仍按草稿范围保留（不做跨刷新/跨设备持久化）。
  const [queueOnlyDrafts, setQueueOnlyDrafts] = useState<SessionQueueOnlyMap>({});
  const consumedEditIdsRef = useRef<Record<string, Set<string>>>({});
  const isEditDraftConsumed = useCallback((sessionKey: string, actionId: string) => {
    return consumedEditIdsRef.current[sessionKey]?.has(actionId) === true;
  }, []);
  const markEditDraftConsumed = useCallback((sessionKey: string, actionId: string) => {
    const existing = consumedEditIdsRef.current[sessionKey] ?? new Set<string>();
    existing.add(actionId);
    consumedEditIdsRef.current[sessionKey] = existing;
  }, []);
  // 历史会话区（spec §7.1）：historyOpen = 历史页开关；archiveSelected = 当前查看的
  // 归档会话（历史页 → 归档详情）。激活回执（onActivated）一次清两级——乐观回看板
  const [historyOpen, setHistoryOpen] = useState(false);
  const [archiveSelected, setArchiveSelected] = useState<ArchivedSession | null>(null);
  // onPaired 双通道复用（PairPage 手动配对成功 / Board 首拍探测成功）：
  // Board 侧一次挂载只发一次，重复置 true 时 React 对相同值自动 bail out，无谓重渲染可忽略
  const onPaired = useCallback(() => setPaired(true), []);
  const resetPairing = useCallback(() => {
    const nextEpoch = newDraftHostEpoch();
    pairingEpochRef.current = nextEpoch;
    pairStatusSeqRef.current += 1; // 旧配对状态响应一并作废
    setDraftHostEpoch(nextEpoch);
    setSelected(null);
    setComposerDrafts({});
    setEditDrafts({});
    setQueueOnlyDrafts({});
    consumedEditIdsRef.current = {};
    setHistoryOpen(false);
    setArchiveSelected(null);
  }, []);
  // 新 PIN 建立配对：新凭据 → 按既有规则清理旧分区（草稿/只入队/消费账/路由）。
  const onManualPaired = useCallback(() => {
    resetPairing();
    setPendingApproval(false);
    setPaired(true);
  }, [resetPairing]);
  // 原 Cookie 恢复批准：旧 Cookie/设备身份不变，草稿所有者与版本也不变——
  // 手机本地的原动作（含只入队稿与消费账）必须原样保留，恢复只把在飞的旧状态
  // 请求判废：seq 递增后，任何旧 /pair/status 的迟到响应都过不了序号门。
  // 绝不在这里 POST / 重发旧动作，也不重置 draftHostEpoch/pairingEpochRef。
  const onRestoredPaired = useCallback(() => {
    pairStatusSeqRef.current += 1;
    setSelected(null);
    setHistoryOpen(false);
    setArchiveSelected(null);
    setPendingApproval(false);
    setPaired(true);
  }, []);
  // 服务端明确 401/403（真吊销/设备失效）：清等待态与草稿，回 PIN 表单。
  // 网络错误不会走到这里（PairPage 只对 `unpaired` 结果触发）。
  const onPairingRevoked = useCallback(() => {
    resetPairing();
    setPendingApproval(false);
    setPaired(false);
  }, [resetPairing]);
  // sessions 通道 403 是**唯一**判废入口，但候选里它同时覆盖「待本机批准」与
  // 「真吊销」两种语义。这里用最小状态查询区分：
  // - paired+approved:false → 等待页（保 Cookie/设备身份与草稿，不重输 PIN）；
  // - paired+approved:true → 竞态下已批准，保持看板；
  // - unpaired / 旧后端无端点 → 原语义回配对页；
  // - 状态查询网络失败 → 进等待页继续核对（网络错误绝不当吊销）。

  const onUnpaired = useCallback(() => {
    const epoch = pairingEpochRef.current;
    const seq = ++pairStatusSeqRef.current;
    void (async () => {
      try {
        const status = await Promise.race([
          fetchPairStatus(),
          new Promise<never>((_, reject) =>
            setTimeout(() => reject(new Error("pair_status_timeout")), 5000)
          ),
        ]);
        if (pairingEpochRef.current !== epoch || pairStatusSeqRef.current !== seq) {
          return;
        }
        if (status.state === "paired" && !status.approved) {
          // 待本机批准：保 Cookie/设备身份与草稿，回等待页；清掉当前面板
          // （详情/历史）以便批准后落在看板。
          setSelected(null);
          setHistoryOpen(false);
          setArchiveSelected(null);
          setPendingApproval(true);
          setPaired(false);
          return;
        }
        if (status.state === "paired" && status.approved) {
          setPendingApproval(false);
          setPaired(true);
          return;
        }
        if (status.state === "unpaired" || status.state === "unsupported") {
          resetPairing(); // 换代 + 递增序号 + 清旧分区（明确吊销）
          setPendingApproval(false);
          setPaired(false);
          return;
        }
        // unknown：服务端状态不可识别（中间层改写/坏 JSON 等）——不判吊销，
        // 进等待页只重查最小状态，绝不回 PIN 或抢跑业务请求。
        setSelected(null);
        setHistoryOpen(false);
        setArchiveSelected(null);
        setPendingApproval(true);
        setPaired(false);
      } catch {
        if (pairingEpochRef.current !== epoch || pairStatusSeqRef.current !== seq) {
          return;
        }
        setSelected(null);
        setHistoryOpen(false);
        setArchiveSelected(null);
        setPendingApproval(true);
        setPaired(false);
      }
    })();
  }, [resetPairing]);
  // T2 2.1：页面刷新/重开后的首次探测同样先问最小状态端点——
  // 已批准 → 直接看板；待批准 → 等待页（不挂业务数据）；明确吊销 → PIN 表单。
  // 旧后端无此端点（unsupported）→ 回落 Board 首拍探测。
  // 网络异常/5xx：保持探测页、不挂 Board、不发业务请求，按固定间隔重查
  // `/pair/status`；恢复且 approved:true 才进看板（或按真实结果转待批准/PIN）。
  useEffect(() => {
    if (paired !== null) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const schedule = () => {
      if (!alive) return;
      timer = setTimeout(() => void probe(), 2500);
    };
    const probe = async () => {
      timer = null;
      try {
        const status = await fetchPairStatus();
        if (!alive) return;
        setProbeNetworkError(false);
        if (status.state === "paired") {
          setPendingApproval(!status.approved);
          setPaired(status.approved);
        } else if (status.state === "unpaired") {
          setPendingApproval(false);
          setPaired(false);
        } else if (status.state === "unsupported") {
          // 仅明确的旧后端特征（404/405/空体 403）：回落 Board 首拍探测。
          setBoardProbeEnabled(true);
        } else {
          // unknown：状态不可识别，保持探测页并只重查本端点；不挂 Board、
          // 不发业务请求（防止中间层改写状态响应导致抢跑）。
          setProbeNetworkError(true);
          schedule();
        }
      } catch {
        if (!alive) return;
        // 网络异常/5xx：不判吊销、不判待批准、不挂 Board；保持探测页并重试。
        setProbeNetworkError(true);
        schedule();
      }
    };
    void probe();
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [paired]);
  // Board 每拍数据上报（回调引用稳定）：按会话身份找回活会话替换 selected。
  // 找不到（会话已下卡 / 过滤掉）→ 保留原快照（详情页不闪空）；
  // 字段全等 → 复用旧引用（React bail out，零重渲染）
  const handleSessionsChanged = useCallback((sessions: Session[]) => {
    setSelected((prev) => {
      if (prev === null) return prev;
      const live = sessions.find(
        (s) =>
          s.agentType === prev.agentType &&
          s.id === prev.id &&
          (s.agentType !== "dsh" ||
            (prev.dshInstanceId !== undefined && s.dshInstanceId === prev.dshInstanceId))
      );
      if (live === undefined || shallowEqualSession(live, prev)) return prev;
      return live;
    });
  }, []);
  // 返回看板：清空选中即可——Board 全程常驻挂载（仅 hidden 类切换），会话数据与
  // 滚动位置原生保留（对齐 paired!=='false' 的既有 hidden 模式）
  const onBackToBoard = useCallback(() => setSelected(null), []);

  return (
    <>
      {/* Board 常驻持轮询（探测也来自轮询首拍）；详情/历史页/未就绪时隐藏
          （hidden 而非卸载：会话数据与轮询保持，返回免重拉）。
          T1/T2：候选模式在 `/pair/status` 确认 approved:true 前不挂载 Board；
          仅旧后端 unsupported / 状态查询网络异常时经 boardProbeEnabled 回落
          既有首拍探测。 */}
      {(paired === true || boardProbeEnabled) && (
        <div className={paired === true && !selected && !historyOpen ? "contents" : "hidden"}>
          <Board
            onPaired={onPaired}
            onUnpaired={onUnpaired}
            onOpenSession={setSelected}
            onOpenHistory={() => setHistoryOpen(true)}
            onSessionsChanged={handleSessionsChanged}
          />
        </div>
      )}
      {paired === true && selected && (
        <SessionDetail
          key={`${selected.agentType}:${selected.dshInstanceId ?? ""}:${selected.id}`}
          session={selected}
          onBack={onBackToBoard}
          composerDrafts={composerDrafts}
          onComposerDraftsChange={setComposerDrafts}
          draftHostEpoch={draftHostEpoch}
          editDrafts={editDrafts}
          onEditDraftsChange={setPairedEditDrafts}
          queueOnlyDrafts={queueOnlyDrafts}
          onQueueOnlyDraftsChange={setQueueOnlyDrafts}
          isEditDraftConsumed={isEditDraftConsumed}
          onEditDraftConsumed={markEditDraftConsumed}
        />
      )}
      {paired === true && historyOpen && !archiveSelected && (
        <ArchiveBoard
          onBack={() => setHistoryOpen(false)}
          onOpenCard={setArchiveSelected}
          onUnpaired={onUnpaired}
        />
      )}
      {paired === true && historyOpen && archiveSelected && (
        <ArchiveDetail
          session={archiveSelected}
          onBack={() => setArchiveSelected(null)}
          onActivated={() => {
            setArchiveSelected(null);
            setHistoryOpen(false);
          }}
        />
      )}
      {/* M5 P3-b：null（探测中）与 false（未配对）分診——探测期渲染连接指示器，
          不再出现密码表单（实测走隧道探测有一二十秒延迟，密码页先出像「时滞掉线」）。
          T2 2.1：pendingApproval 时渲染等待页（唯一轮询 /pair/status），批准后
          同一页面直接进看板；真吊销由 onPairingRevoked 清态回 PIN。 */}
      {paired !== true && (
        <PairPage
          onPaired={onManualPaired}
          probing={paired === null}
          pending={pendingApproval}
          probeNetworkError={probeNetworkError}
          onPairingRevoked={onPairingRevoked}
          onRestoredPaired={onRestoredPaired}
        />
      )}
      {/* T3 未信任预检的 toast 承载面：移动端入口此前零 sonner 挂载（toast 会落进
          虚空，UsageExportActions 同款顾虑）——App 根常驻一枚，路由切换不丢 */}
      <Toaster position="top-center" />
    </>
  );
}
