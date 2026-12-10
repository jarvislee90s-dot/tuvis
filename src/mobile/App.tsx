import { useCallback, useEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { Toaster } from "sonner";
import ArchiveBoard from "./ArchiveBoard";
import ArchiveDetail from "./ArchiveDetail";
import Board from "./Board";
import { windowGeneration } from "./board-logic";
import PairPage from "./PairPage";
import SessionDetail from "./SessionDetail";
import { fetchSessions, type ArchivedSession } from "./api";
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
export default function App() {
  const [paired, setPaired] = useState<boolean | null>(null);
  // 当前查看的会话（board → detail 的唯一路由状态）：null = 看板。
  // T1 活状态流：进入详情时定格的快照经 handleSessionsChanged 按 (agentType,id)
  // 对齐到 Board 既有轮询数据（SSE 跃迁/快照 + 降级 3s 轮询）——停留详情期间
  // status 自动更新（红卡/总结横幅自动切换），无需重进页面
  const [selected, setSelected] = useState<Session | null>(null);
  // B1（重开 TUI 窗口的只读恢复态）：已绑定 windowIdentity 的 opencode 会话在
  // sessions 里找不到活匹配（原窗关闭）时，不再退出详情，而是保留旧 session 对象
  // 继续挂载，并置 true 让面板只呈现「原窗口已关闭」+ 逐窗重选入口。旧锚/旧窗口
  // 内容保持原 windowIdentity 命名空间，绝不与新窗混用。活匹配回来（用户重选
  // 成功后同 id + 新 windowIdentity 的 live 行出现）即清除；返回看板也清除。
  const [windowDetached, setWindowDetached] = useState(false);
  // 用户显式重选成功后由面板回调：当拍 sessions 里可能还没有新窗的 live 行，
  // 记下目标 windowIdentity，下一拍 handleSessionsChanged 据此从 selected.id 的
  // 行里找新窗替换（找不到则保持 detached 等下一拍，绝不按裸 SID 静默切换）。
  const detachedRebindRef = useRef<string | null>(null);
  // selected 的同步影子：handleSessionsChanged 需要同时决定 selected 与
  // windowDetached 两个状态，不能在 setSelected 的函数式 updater 里再 setState，
  // 故以 ref 读当前值、直接提交两个 setState（引用稳定、StrictMode 下不重复副作用）。
  const selectedRef = useRef<Session | null>(null);
  const restoredTargetRef = useRef<{ sessionId: string; windowIdentity: string } | null>(null);
  const latestSessionsRef = useRef<Session[]>([]);
  const handoffRequestRef = useRef<AbortController | null>(null);
  const handoffGenerationRef = useRef(0);
  const [handoffPending, setHandoffPending] = useState(false);
  useEffect(
    () => () => {
      handoffGenerationRef.current++;
      handoffRequestRef.current?.abort();
    },
    []
  );
  const cancelHandoff = useCallback(() => {
    handoffGenerationRef.current++;
    handoffRequestRef.current?.abort();
    handoffRequestRef.current = null;
    restoredTargetRef.current = null;
    setHandoffPending(false);
  }, []);
  // 历史会话区（spec §7.1）：historyOpen = 历史页开关；archiveSelected = 当前查看的
  // 归档会话（历史页 → 归档详情）。激活回执（onActivated）一次清两级——乐观回看板
  const [historyOpen, setHistoryOpen] = useState(false);
  const [archiveSelected, setArchiveSelected] = useState<ArchivedSession | null>(null);
  // onPaired 双通道复用（PairPage 手动配对成功 / Board 首拍探测成功）：
  // Board 侧一次挂载只发一次，重复置 true 时 React 对相同值自动 bail out，无谓重渲染可忽略
  const onPaired = useCallback(() => setPaired(true), []);
  const onUnpaired = useCallback(() => {
    cancelHandoff();
    latestSessionsRef.current = [];
    selectedRef.current = null;
    setSelected(null);
    setWindowDetached(false);
    detachedRebindRef.current = null;
    setArchiveSelected(null);
    setHistoryOpen(false);
    setPaired(false);
  }, [cancelHandoff]);
  // Board 每拍数据上报（回调引用稳定）：按会话身份找回活会话替换 selected。
  // 已绑定窗口下卡即退出详情，不拿旧快照或同 SID 的兄弟窗口补位。
  // 字段全等 → 复用旧引用（React bail out，零重渲染）
  const handleSessionsChanged = useCallback(
    (sessions: Session[]) => {
      latestSessionsRef.current = sessions;
      const target = restoredTargetRef.current;
      if (target) {
        const restored = sessions.find(
          (s) =>
            s.agentType === "opencode" &&
            s.id === target.sessionId &&
            s.windowIdentity === target.windowIdentity
        );
        if (restored) {
          cancelHandoff();
          selectedRef.current = restored;
          setWindowDetached(false);
          setSelected(restored);
        }
        return;
      }
      const prev = selectedRef.current;
      if (prev === null) return;
      // B1：重选成功后记下的目标 windowIdentity 只用于「同 id + 该新窗」的精确匹配，
      // 绝不退化成「同 SID 任意窗」——找不到就保持 detached 等下一拍。
      const reboundWindow = detachedRebindRef.current;
      const live = sessions.find(
        (s) =>
          s.agentType === prev.agentType &&
          s.id === prev.id &&
          (s.agentType !== "opencode" ||
            (reboundWindow !== null
              ? s.windowIdentity === reboundWindow
              : (s.windowIdentity === prev.windowIdentity &&
                  (prev.windowIdentity !== undefined ||
                    (typeof windowGeneration(prev) === "string" &&
                      s.pid === prev.pid &&
                      windowGeneration(s) === windowGeneration(prev)) ||
                    (windowGeneration(prev) === undefined &&
                      windowGeneration(s) === undefined &&
                      sessions.filter((row) => row.agentType === "opencode" && row.id === prev.id)
                        .length === 1 &&
                      s.pid === prev.pid))) ||
                // 扫描行只升级到同一进程代际的原生行，PID 相同不排除进程已被替换。
                (prev.windowIdentity === undefined &&
                  s.windowIdentity !== undefined &&
                  s.pid === prev.pid &&
                  typeof windowGeneration(prev) === "string" &&
                  windowGeneration(s) === windowGeneration(prev)))) &&
          (s.agentType !== "dsh" ||
            (prev.dshInstanceId !== undefined && s.dshInstanceId === prev.dshInstanceId))
      );
      if (live !== undefined) {
        // 活匹配出现（含重选后的新窗 live 行）：更新为 live 并清除 detached。
        detachedRebindRef.current = null;
        setWindowDetached(false);
        selectedRef.current = live;
        if (!shallowEqualSession(live, prev)) setSelected(live);
        return;
      }
      if (
        prev.agentType === "opencode" &&
        (prev.windowIdentity !== undefined || typeof windowGeneration(prev) === "string")
      ) {
        // 原窗已关闭但可能重开：保留 prev 继续挂载（只读恢复），不再退出详情。
        setWindowDetached(true);
        return;
      }
      // 非绑定窗会话保持既有行为（无匹配即留在原对象，不特别处理）。
    },
    [cancelHandoff]
  );

  const readRestoredWindow = useCallback(async () => {
    const target = restoredTargetRef.current;
    if (!target) return;
    handoffRequestRef.current?.abort();
    const controller = new AbortController();
    handoffRequestRef.current = controller;
    const generation = handoffGenerationRef.current;
    const timer = setTimeout(() => controller.abort(), 5000);
    try {
      const snapshot = await fetchSessions<{ sessions: Session[] }>(controller.signal);
      if (controller.signal.aborted || generation !== handoffGenerationRef.current) return;
      if (snapshot === null) {
        onUnpaired();
        return;
      }
      handleSessionsChanged(snapshot.sessions);
    } catch {
      // 保留已确认目标和重读入口，网络错误或超时不触发起窗。
    } finally {
      clearTimeout(timer);
      if (handoffRequestRef.current === controller) handoffRequestRef.current = null;
    }
  }, [handleSessionsChanged, onUnpaired]);
  /** 打开会话：同步影子 ref，并清掉上一会话可能残留的 detached/重选目标。 */
  const onOpenSession = useCallback(
    (session: Session) => {
      cancelHandoff();
      selectedRef.current = session;
      setWindowDetached(false);
      detachedRebindRef.current = null;
      setSelected(session);
    },
    [cancelHandoff]
  );
  /** B1：面板逐窗重选成功后回调——记下目标 windowIdentity，等下一拍 sessions 里
   *  出现「同 id + 新窗」的 live 行再替换 selected（找不到则保持 detached 等下一拍）。
   *  绝不按裸 SID 静默切换，也不在这里主动改 selected。 */
  const onWindowIdentityChanged = useCallback((newWindowIdentity: string) => {
    detachedRebindRef.current = newWindowIdentity;
  }, []);
  // 返回看板：清空选中即可——Board 全程常驻挂载（仅 hidden 类切换），会话数据与
  // 滚动位置原生保留（对齐 paired!=='false' 的既有 hidden 模式）；同时清 detached。
  const onBackToBoard = useCallback(() => {
    selectedRef.current = null;
    setWindowDetached(false);
    detachedRebindRef.current = null;
    setSelected(null);
  }, []);

  return (
    <>
      {/* Board 常驻持轮询（探测也来自轮询首拍）；未配对态 / 查看详情 / 历史页时隐藏
          （hidden 而非卸载：会话数据与轮询保持，返回免重拉） */}
      {paired !== false && (
        <div className={paired === true && !selected && !historyOpen ? "contents" : "hidden"}>
          <Board
            onPaired={onPaired}
            onUnpaired={onUnpaired}
            onOpenSession={onOpenSession}
            onOpenHistory={() => {
              cancelHandoff();
              setHistoryOpen(true);
            }}
            onSessionsChanged={handleSessionsChanged}
          />
        </div>
      )}
      {paired === true && handoffPending && !selected && !historyOpen && (
        <div role="status" className="mx-auto max-w-3xl px-4 py-2 text-sm text-[var(--mut)]">
          <span>{i18n.t("mobile.archive.restoreViewPending")}</span>{" "}
          <button type="button" onClick={() => void readRestoredWindow()} className="underline">
            {i18n.t("mobile.archive.restoreViewRetry")}
          </button>
        </div>
      )}
      {paired === true && selected && (
        <SessionDetail
          key={`${selected.agentType}:${selected.windowIdentity ?? selected.dshInstanceId ?? windowGeneration(selected) ?? ""}:${selected.id}`}
          session={selected}
          windowDetached={windowDetached}
          onWindowIdentityChanged={onWindowIdentityChanged}
          onBack={onBackToBoard}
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
          onActivated={(target) => {
            cancelHandoff();
            setArchiveSelected(null);
            setHistoryOpen(false);
            if (target) {
              restoredTargetRef.current = target;
              setHandoffPending(true);
              handleSessionsChanged(latestSessionsRef.current);
              if (restoredTargetRef.current) void readRestoredWindow();
            }
          }}
        />
      )}
      {/* M5 P3-b：null（探测中）与 false（未配对）分診——探测期渲染连接指示器，
          不再出现密码表单（实测走隧道探测有一二十秒延迟，密码页先出像「时滞掉线」） */}
      {paired !== true && <PairPage onPaired={onPaired} probing={paired === null} />}
      {/* T3 未信任预检的 toast 承载面：移动端入口此前零 sonner 挂载（toast 会落进
          虚空，UsageExportActions 同款顾虑）——App 根常驻一枚，路由切换不丢 */}
      <Toaster position="top-center" />
    </>
  );
}
