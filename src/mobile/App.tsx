import { memo, useCallback, useRef, useState, useSyncExternalStore } from "react";
import { Toaster } from "sonner";
import ArchiveBoard from "./ArchiveBoard";
import ArchiveDetail from "./ArchiveDetail";
import Board from "./Board";
import PairPage from "./PairPage";
import SessionDetail from "./SessionDetail";
import type { ArchivedSession } from "./api";
import {
  EMPTY_WORKSPACE_STATE,
  createWorkspaceStore,
  workspaceKey,
  type WorkspaceState,
  type WorkspaceStore,
} from "./workspace-state";
import type { Session } from "@/types/session";

/** Session 字段全为原始值（string|number|boolean|null）→ 逐字段浅比较即全等。
 *  T1 活状态流：用于「活会话与本轮数据无变化时复用旧引用」，避免每拍数据都换
 *  selected 对象身份引起详情页无谓重渲染 */
function shallowEqualSession(a: Session, b: Session): boolean {
  const keys = Object.keys(a) as (keyof Session)[];
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((k) => a[k] === b[k]);
}

/** T05：工作区快照每次草稿/滚动写回都会让 App 重渲染；Board 常驻 hidden 挂载，
 *  但不应跟着详情页的输入逐键重渲染。Board 的入参全部由 App 稳定持有，memo 后
 *  父层状态变化不会触碰它（Board 自身 SSE/轮询仍照常更新自己）。 */
const BoardView = memo(Board);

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
  // 历史会话区（spec §7.1）：historyOpen = 历史页开关；archiveSelected = 当前查看的
  // 归档会话（历史页 → 归档详情）。激活回执（onActivated）一次清两级——乐观回看板
  const [historyOpen, setHistoryOpen] = useState(false);
  const [archiveSelected, setArchiveSelected] = useState<ArchivedSession | null>(null);
  // ===== T05：会话级工作区状态（草稿 / 阅读锚点 / 预览目标 / 文件筛选） =====
  // store 生命周期 = App 生命周期：返回看板、切 A→B→A、打开/关闭局部预览都不销毁
  // 会话状态；键按「配对主机 origin + 工具:会话」隔离，A 与 B 绝不共享。
  const workspaceStoreRef = useRef<WorkspaceStore | null>(null);
  if (workspaceStoreRef.current === null) {
    workspaceStoreRef.current = createWorkspaceStore();
  }
  const workspaceStore = workspaceStoreRef.current;
  /** 主机归属：一个远程 origin = 一个配对主机（T05 只要求内存态，不做跨刷新持久化） */
  const workspaceScope = typeof window === "undefined" ? "server" : window.location.origin;
  const activeWorkspaceKey = selected === null ? null : workspaceKey(workspaceScope, selected);
  const subscribeWorkspace = useCallback(
    (onChange: () => void) => {
      if (activeWorkspaceKey === null) return () => {};
      return workspaceStore.subscribe(activeWorkspaceKey, onChange);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  const getWorkspaceSnapshot = useCallback(() => {
    if (activeWorkspaceKey === null) return EMPTY_WORKSPACE_STATE;
    return workspaceStore.get(activeWorkspaceKey);
  }, [activeWorkspaceKey, workspaceStore]);
  // 未选中会话时返回模块级冻结空快照（引用稳定，避免 useSyncExternalStore 循环）
  const workspaceSnapshot = useSyncExternalStore(
    subscribeWorkspace,
    getWorkspaceSnapshot,
    getWorkspaceSnapshot
  );
  const updateWorkspace = useCallback(
    (patch: Partial<WorkspaceState>) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.update(activeWorkspaceKey, patch);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  // onPaired 双通道复用（PairPage 手动配对成功 / Board 首拍探测成功）：
  // Board 侧一次挂载只发一次，重复置 true 时 React 对相同值自动 bail out，无谓重渲染可忽略
  const onPaired = useCallback(() => setPaired(true), []);
  const onUnpaired = useCallback(() => setPaired(false), []);
  // Board 每拍数据上报（回调引用稳定）：按会话身份找回活会话替换 selected。
  // 找不到（会话已下卡 / 过滤掉）→ 保留原快照（详情页不闪空）；
  // 字段全等 → 复用旧引用（React bail out，零重渲染）
  const handleSessionsChanged = useCallback((sessions: Session[]) => {
    setSelected((prev) => {
      if (prev === null) return prev;
      const live = sessions.find((s) => s.agentType === prev.agentType && s.id === prev.id);
      if (live === undefined || shallowEqualSession(live, prev)) return prev;
      return live;
    });
  }, []);
  // 返回看板：清空选中即可——Board 全程常驻挂载（仅 hidden 类切换），会话数据与
  // 滚动位置原生保留（对齐 paired!=='false' 的既有 hidden 模式）
  const onBackToBoard = useCallback(() => setSelected(null), []);
  // 历史入口回调稳定化（BoardView 是 memo 边界，内联函数会破坏 memo 收益）
  const onOpenHistory = useCallback(() => setHistoryOpen(true), []);

  return (
    <>
      {/* Board 常驻持轮询（探测也来自轮询首拍）；未配对态 / 查看详情 / 历史页时隐藏
          （hidden 而非卸载：会话数据与轮询保持，返回免重拉） */}
      {paired !== false && (
        <div className={paired === true && !selected && !historyOpen ? "contents" : "hidden"}>
          <BoardView
            onPaired={onPaired}
            onUnpaired={onUnpaired}
            onOpenSession={setSelected}
            onOpenHistory={onOpenHistory}
            onSessionsChanged={handleSessionsChanged}
          />
        </div>
      )}
      {paired === true && selected && activeWorkspaceKey !== null && (
        <SessionDetail
          // T05：工作区键同时作 React key——切会话时详情页局部状态（展开/滚动 DOM 等）
          // 干净重挂，会话级状态由 App 的 store 恢复
          key={activeWorkspaceKey}
          session={selected}
          onBack={onBackToBoard}
          workspaceKey={activeWorkspaceKey}
          workspace={workspaceSnapshot}
          onWorkspaceChange={updateWorkspace}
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
          不再出现密码表单（实测走隧道探测有一二十秒延迟，密码页先出像「时滞掉线」） */}
      {paired !== true && <PairPage onPaired={onPaired} probing={paired === null} />}
      {/* T3 未信任预检的 toast 承载面：移动端入口此前零 sonner 挂载（toast 会落进
          虚空，UsageExportActions 同款顾虑）——App 根常驻一枚，路由切换不丢 */}
      <Toaster position="top-center" />
    </>
  );
}
