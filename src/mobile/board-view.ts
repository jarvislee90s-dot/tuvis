// 移动看板视图投影（T03）：排序 / 项目分组 —— 纯函数层，零 React、零 i18n 依赖
// 职责边界：
// - 本模块只消费「已按工具过滤」的会话快照，产出一份可直接渲染的分组视图；
// - 三种排序互斥：time（严格最近活动）/ status（沿用 board-logic.sortSessions 优先级）/
//   project（按完整项目目录分组，组间最新活动倒序，组内最近活动倒序）；
// - 密度只是随模式透传（渲染层决定四行卡片或一行紧凑列表），不影响分组与排序；
// - 展示文案由调用方经 labels 传入（「未归类」等），投影本身不读 i18n——语言切换由
//   渲染层重新投影，T04 缓存时也不会冻结某个语言的标签；
// - T04 的置顶与手动组序在此模型上追加：置顶区可置于 sections 之前，手动组序可重排
//   sections（每个 section 带稳定 key / projectPath / latestActivityMs）。
import { sessionIdentityKey, sortSessions } from "./board-logic";
import type { Session } from "@/types/session";

// 稳定身份与 board-logic 共用同一实现（T04 置顶去重也从这里取）
export { sessionIdentityKey } from "./board-logic";

export type BoardSort = "time" | "project" | "status";
export type BoardDensity = "full" | "compact";

export interface BoardViewMode {
  sort: BoardSort;
  density: BoardDensity;
}

/** 投影所需的显示文案：由渲染层按当前语言提供（本模块不读 i18n） */
export interface BoardViewLabels {
  /** 缺少有效项目路径时的分组标题，如「未归类」 */
  ungrouped: string;
}

/** 首次使用的看板呈现：按时间 + 完整卡片（T03 不做偏好持久化，T04 接管） */
export const DEFAULT_BOARD_VIEW: BoardViewMode = { sort: "time", density: "full" };

/** 一个可渲染的看板段：time/status 恒为单一列表；project 每个目录一段。 */
export interface BoardSection {
  /** 稳定键：project 模式 = 归一化完整目录；time/status = "all"；未归类 = 固定内部键 */
  key: string;
  /** 组标题：project 模式 = 目录末段 / 「未归类」；time/status = null（不显示分组标题） */
  label: string | null;
  /** 归一化完整项目目录；null = 未归类或非项目排序 */
  projectPath: string | null;
  sessions: Session[];
  /** 段内最新有效活动（epoch ms）；全部无效时为 null（T04 新组插入排序会用到） */
  latestActivityMs: number | null;
  /** 渲染出的组标题是否与别的组重名（重名时渲染层需要补完整路径以便区分） */
  labelCollision: boolean;
}

/** 看板投影结果（渲染层唯一消费入口）。 */
export interface BoardView {
  sort: BoardSort;
  density: BoardDensity;
  sections: BoardSection[];
  /** 入参会话总数（= 各 section 会话数之和；去重/遗漏回归用） */
  sessionCount: number;
}

/** 未归类段的内部 key（不暴露给用户；group 身份以 projectPath=null 表达） */
const UNGROUPED_SECTION_KEY = "__tuvis_ungrouped__";

/** 归一化项目路径：去首尾空白；空白与 "."（含 "./"）视为无效；统一分隔符并去掉尾分隔符。
 *  返回 null 表示「未归类」。完整路径作为分组键——同名不同目录不会误并。
 *  已知边界（有意不过度归一化）：大小写差异（大小写不敏感文件系统上的同一目录）不合并；
 *  内部重复分隔符（`/work//alpha`）与 `..` 不折叠——留给宿主提供规范路径。 */
export function normalizeProjectPath(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (trimmed === "" || trimmed === ".") return null;
  let normalized = trimmed.replace(/\\/g, "/");
  // 保留根路径 "/" 与 Windows 盘符根 "C:/"，其余去掉末尾分隔符（同一目录两种写法归并）
  if (normalized.length > 1 && !/^[A-Za-z]:\/$/.test(normalized)) {
    normalized = normalized.replace(/\/+$/, "");
  }
  // 归一化后再判一次 "."（例如 "./" 去尾斜杠后等价于点号）
  if (normalized === "" || normalized === ".") return null;
  return normalized;
}

/** 组标题：取完整目录的末段；末段为空（根路径）时回落 projectName。 */
export function projectGroupLabel(projectPath: string, fallbackName?: string | null): string {
  const segments = projectPath.split("/").filter(Boolean);
  const last = segments[segments.length - 1];
  if (last) return last;
  const fallback = fallbackName?.trim();
  return fallback ? fallback : projectPath;
}

/** Date.parse 的无效值统一为 null（null 排在本排序范围末尾） */
function parsedActivity(session: Session): number | null {
  const time = Date.parse(session.lastActivityAt);
  return Number.isNaN(time) ? null : time;
}

/** 时间倒序 + 稳定身份升序（无效时间垫底）——时间排序与组内排序共用。 */
function compareActivityDesc(a: Session, b: Session): number {
  const ta = parsedActivity(a);
  const tb = parsedActivity(b);
  if (ta === null && tb === null) return compareSessionIdentity(a, b);
  if (ta === null) return 1;
  if (tb === null) return -1;
  if (ta !== tb) return tb - ta;
  return compareSessionIdentity(a, b);
}

function compareSessionIdentity(
  a: Pick<Session, "agentType" | "id">,
  b: Pick<Session, "agentType" | "id">
): number {
  const ka = sessionIdentityKey(a);
  const kb = sessionIdentityKey(b);
  return ka < kb ? -1 : ka > kb ? 1 : 0;
}

/** 段内最新有效活动；全部无效 → null */
function latestActivity(sessions: Session[]): number | null {
  let latest: number | null = null;
  for (const session of sessions) {
    const time = parsedActivity(session);
    if (time === null) continue;
    if (latest === null || time > latest) latest = time;
  }
  return latest;
}

/** 项目组间次序：最新活动降序 → 无效时间垫底 → 同值按完整目录键升序。
 *  未归类段不参与本比较（由 projectBoardView 强制放在最后）。 */
function compareGroupOrder(a: BoardSection, b: BoardSection): number {
  const ta = a.latestActivityMs;
  const tb = b.latestActivityMs;
  if (ta === null && tb === null) return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
  if (ta === null) return 1;
  if (tb === null) return -1;
  if (ta !== tb) return tb - ta;
  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
}

/** 看板投影：把已过滤会话按当前模式排成可渲染的分组/列表。
 *  - time：严格 lastActivityAt 降序（无效末尾，同值按稳定身份升序），单一列表；
 *  - status：沿用 sortSessions 的「等待 → 运行 → 空闲」优先级，同级时间降序，单一列表；
 *  - project：按归一化完整目录分组；组间最新活动降序（无效组垫底，同值按目录键升序），
 *    组内时间降序；缺有效路径的会话合并为「未归类」，恒排最后。
 *  入参不被修改，返回的 Session 仍是原对象引用（T04 置顶去重与选择身份共用）。
 *  labels 由渲染层按当前语言提供，本函数不读 i18n。 */
export function projectBoardView(
  sessions: Session[],
  mode: BoardViewMode,
  labels: BoardViewLabels
): BoardView {
  if (mode.sort !== "project") {
    const ordered =
      mode.sort === "status" ? sortSessions(sessions) : [...sessions].sort(compareActivityDesc);
    return {
      sort: mode.sort,
      density: mode.density,
      sections: [
        {
          key: "all",
          label: null,
          projectPath: null,
          sessions: ordered,
          latestActivityMs: latestActivity(ordered),
          labelCollision: false,
        },
      ],
      sessionCount: sessions.length,
    };
  }

  const buckets = new Map<string, Session[]>();
  const ungrouped: Session[] = [];
  for (const session of sessions) {
    const projectPath = normalizeProjectPath(session.projectPath);
    if (projectPath === null) {
      ungrouped.push(session);
      continue;
    }
    const bucket = buckets.get(projectPath);
    if (bucket) bucket.push(session);
    else buckets.set(projectPath, [session]);
  }

  const sections: BoardSection[] = [];
  for (const [projectPath, groupSessions] of buckets) {
    const ordered = [...groupSessions].sort(compareActivityDesc);
    sections.push({
      key: projectPath,
      label: projectGroupLabel(projectPath, ordered[0]?.projectName),
      projectPath,
      sessions: ordered,
      latestActivityMs: latestActivity(ordered),
      labelCollision: false,
    });
  }
  sections.sort(compareGroupOrder);

  if (ungrouped.length > 0) {
    const ordered = [...ungrouped].sort(compareActivityDesc);
    sections.push({
      key: UNGROUPED_SECTION_KEY,
      label: labels.ungrouped,
      projectPath: null,
      sessions: ordered,
      latestActivityMs: latestActivity(ordered),
      labelCollision: false,
    });
  }

  // 同名组检测：渲染出的标题重名时标记，渲染层补完整路径（规范 §2.2「同名时提供可查看的路径」）。
  // 「未归类」也参与计数：若真实目录恰好同名，目录组会补路径以示区分。
  const labelCounts = new Map<string, number>();
  for (const section of sections) {
    const label = section.label ?? "";
    labelCounts.set(label, (labelCounts.get(label) ?? 0) + 1);
  }
  for (const section of sections) {
    section.labelCollision = (labelCounts.get(section.label ?? "") ?? 0) > 1;
  }

  return { sort: "project", density: mode.density, sections, sessionCount: sessions.length };
}
