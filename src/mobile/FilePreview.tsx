// 文件预览浮窗（M3 Task 8，P9）：会话项目目录内文件的安全只读预览。
// - 图片 mime → <img>（同源 fetch blob → object URL，卸载/换文件时 revoke）；
// - markdown → ReactMarkdown 渲染；其他文本 → <pre><code> 语法高亮
//   （highlight.js/lib/common，与 rehype-highlight 共享同一份 lowlight/highlight.js
//   模块，不产生重复打包）；
// - 源码/渲染双态（M5 B4，线稿 seg）：仅 .md 与 .html 出现切换器——.md 源码态
//   回落源码高亮；.html 渲染态 = 沙箱 iframe（sandbox="allow-scripts"，无
//   same-origin，与看板数据隔离）；其余类型与图片不显示 seg；
// - 越界 / 超限 / 不存在对外一律 403（后端探测面最小化）→「无法预览该文件」错误态；
// - 手机现实（Task 8 裁决）：split = 上对话下文件（纵向分屏，由 SessionDetail 排版），
//   fullscreen = 全屏浮层；默认 fullscreen，切换控件在 SessionDetail（mode 是受控 prop）。
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { currentPairingEpoch, isPairingEpochCurrent, subscribePairingEpoch } from "./pairing-epoch";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import hljs from "highlight.js/lib/common";
import { ArrowLeft, Crosshair, X } from "lucide-react";
import i18n from "@/i18n";
import PreviewModeSwitcher, { type PreviewMode } from "./PreviewModeSwitcher";
import { fileKindOf } from "./FilePanel";
import {
  ApiError,
  currentConfirmedHostId,
  fetchDshMedia,
  fetchFile,
  fileReadRejection,
  type FileReadRejection,
  fetchHost,
  fetchStagedAttachmentPreview,
  type FilePayload,
} from "./api";
import {
  sessionIdentityKey,
  etaRemainingText,
  formatBytes,
  transferRateBps,
  type TransferSample,
} from "./board-logic";
import type { ArtifactAddress } from "./artifact-links";
import type { Session } from "@/types/session";

interface FilePreviewProps {
  /** 所属会话（file 端点按 session_id 找项目目录，数据同源铁律 3） */
  session: Session;
  /** 待预览的文件路径（绝对或相对项目目录，端点侧 read_file_safe 解析） */
  filePath: string;
  /** 链接片段独立于授权文件路径。 */
  fragment?: string;
  mediaRefId?: string;
  stagedAttachmentId?: string;
  /** 呈现形态：split=上对话下文件 / split-h=左对话右文件 / fullscreen=全屏浮层
   *  （只影响容器布局语义，布局本身由 SessionDetail 承担） */
  mode: PreviewMode;
  /** 布局切换回调（Bug 2，M3 验收）：T1 sheet 化后切换器唯一实例在 SessionDetail 顶栏
   *  sheet bar（S5 裁决）——本 prop 仅直接用法/既有测试显式传入时才渲染页头三态切换控件，
   *  切换仍由持有方拥有 mode */
  onModeChange?: (mode: PreviewMode) => void;
  /** 返回文件列表（M3+）：从面板进入时提供 → 页头显示返回按钮；
   *  从消息正文链接进入（backToList=false）时缺省不渲染，既有行为不变 */
  onBack?: () => void;
  /** 字号档位（2026-09-16 用户裁决）：只作用于预览内容区（页头不受影响）。
   *  缺省 1（100%，不覆写 CSS 变量） */
  fontScale?: number;
  /** 关闭预览。T1 审查 S5 唯一实例裁决：关闭钮上收 SessionDetail 顶栏 sheet bar——
   *  SessionDetail 不再传本 prop（页头关闭钮不渲染）；直接用法/既有测试传值仍渲染，
   *  行为不变 */
  onClose?: () => void;
  /** 显式打开计数（Task 6）：同一路径每次被用户显式打开时 +1，作为重新读取的
   *  刷新键——预览仍开着、磁盘内容已变，再点一次也显示当前内容。宽窄屏/布局切换
   *  不是新的打开，不进入本键；缺省 0（挂载即读，旧行为不变）。 */
  refreshKey?: number;
  /** 定位最近正文引用（Task 7）：与文件池来源按钮走**同一个**五页有界查找流程。
   *  缺省不渲染定位按钮（其他工具/既有直接用法不变）。
   *  C13：传入地址时会连带该地址一起交给调用方——打开「未列入文件表」的文档后，
   *  反查必须回到点击的那条消息，而不是退化成最近一次同路径引用。 */
  onLocate?: (address: ArtifactAddress | null) => void;
  /** C13：本预览的单一文件地址（含 messageId/fragment/lineRange）。给出时：
   *  定位回调带上该地址、页面挂 `data-artifact-message-id` 供反查断言，
   *  且**主机身份从地址取**（点击时冻结的已证目标），不再读全局确认缓存。 */
  address?: ArtifactAddress | null;
  /** C13：本次打开的来源（显式接线优先）。缺省时按以下顺序推断：
   *  传了 onBack（从文件看板进入，backToList=true）→ tree；地址带 messageId →
   *  message；否则 → restore。T12 接线后应从 `openFile`/`openFileFromList`
   *  分别显式传 "message"/"tree"，消除推断。 */
  openFrom?: "message" | "tree";
  /** 逐窗归属（P3-4b，Windows OpenCode 原生窗口）：透传给 `/file` 的
   *  `windowIdentity`，由后端按该窗已验原生 directory 解析相对路径。缺省回落
   *  `session.windowIdentity`（同源，避免调用方漏传）；都无 = 旧全局路径不变。 */
  windowIdentity?: string;
  onFileRejected?: (reason: FileReadRejection) => void;
  expectedBinding?: string;
  windowReadEpoch?: number;
  expectedHostId?: string;
}

type LoadState =
  | { phase: "loading" }
  | {
      phase: "error";
      status: number | null;
      /** 403 响应体的结构化原因码。 */
      errorData: Record<string, unknown> | null;
    }
  | { phase: "ok"; payload: FilePayload };

const LOADING_PREVIEW = { phase: "loading" } as const;

/** 大文本只做有界纯文本分页，不把整篇交给高亮、Markdown 或 iframe。 */
const LARGE_TEXT_THRESHOLD_CHARS = 256 * 1024;
const LARGE_TEXT_PAGE_CHARS = 64 * 1024;

/** 64 KiB 是 UTF-16 code-unit 渲染预算，不是可切断 surrogate pair 的授权。
 *  若边界落在高/低代理之间，把完整码点移到下一页；范围连续且无重叠，
 *  顺序拼接所有页可逐 code-unit 还原原文。 */
function largeTextPageRanges(content: string): Array<[number, number]> {
  const ranges: Array<[number, number]> = [];
  let start = 0;
  while (start < content.length) {
    let end = Math.min(content.length, start + LARGE_TEXT_PAGE_CHARS);
    if (end < content.length) {
      const previous = content.charCodeAt(end - 1);
      const next = content.charCodeAt(end);
      const splitsPair =
        previous >= 0xd800 && previous <= 0xdbff && next >= 0xdc00 && next <= 0xdfff;
      if (splitsPair) end -= 1;
    }
    ranges.push([start, end]);
    start = end;
  }
  return ranges;
}

/** 预览失败类别（C13 分诊对齐：400 / 403 / 409 / 503 / 404 各自可判定，不共用兜底）。
 *  身份类失败三分（评审 Major 1「缺证分诊」）：
 *  - `missing_host`：**客户端**还没有已确认主机（400 missing_expected_host_id）——
 *    可重新确认后取得身份；
 *  - `host_unverified`：**服务器**无法验证自己的身份（503 host_unverified）——
 *    不是换主机，不得永久失效；可稍后重试或再确认；
 *  - `host_changed`：双方都有身份但确实不一致（409/旧 403 host_changed）——
 *    只影响当前预览，重新确认由本次打开动作拥有。 */
export type PreviewFailureKind =
  | "bad_request"
  | "missing_host"
  | "host_unverified"
  | "forbidden"
  | "host_changed"
  | "conflict"
  | "not_found"
  | "network";

/** 失败类别的重试能力：`retryable` = 普通「重试」有意义；`reconfirmHost` = 只有
 *  「重新确认主机」能恢复（旧身份再发只会再失败）；两者都 false = 事实性失败，
 *  不给任何重试入口（正常 404 的缺文件、缺参且与身份无关的 400）。 */
export interface PreviewFailureTriage {
  kind: PreviewFailureKind;
  retryable: boolean;
  reconfirmHost: boolean;
}

/** 响应体里的机器码：新端点用 `reasonCode`，旧端点/403 原因用 `error`。 */
function payloadCode(
  data: Record<string, unknown> | null,
  key: "error" | "reasonCode"
): string | null {
  const value = data?.[key];
  return typeof value === "string" && value !== "" ? value : null;
}

/**
 * `/file` 失败 → 可判定类别（C13，评审 Important 7 + Major 1）。
 *
 * 事实口径（与后端契约对齐，见 `remote/api.rs::read_file`）：
 * - 400 = 请求缺参/参数非法。只有 `reasonCode=missing_expected_host_id` 是**身份
 *   缺证**（本地重新确认主机即可补上）；其余缺参重发同一请求不会好，也不该引导
 *   用户去重新确认主机（评审：不能把所有 400 当可复核）。
 * - 403 = 文件被拒（too_large/not_found/not_file/permission_denied/io），或旧后端
 *   把「主机不符」归在 403。文件类原因里 `too_large` / `io` / `permission_denied`
 *   可能因磁盘/权限变化恢复 → 可重试；`not_found` / `not_file` 是事实 → 不重试。
 *   `host_changed` 原因码按身份失败处理。
 * - 409 = 身份冲突（`host_changed`；guarded 端点同口径）→ 只能重新确认主机；
 *   其他 409 按可重试冲突处理。
 * - 503 `host_unverified` = **服务器自身**身份不可验证（不是客户端缺参、也不是
 *   换主机）→ 不永久失效，允许普通重试或重新确认；其他 5xx 按网络类可重试。
 * - 404 = 会话不在快照 / 文件不存在 → 缺文件，不是可恢复状态。
 * - 无状态 = 网络层异常 → 可重试。
 */
export function classifyPreviewError(
  status: number | null,
  data: Record<string, unknown> | null
): PreviewFailureTriage {
  const errorCode = payloadCode(data, "error");
  const reasonCode = payloadCode(data, "reasonCode");
  if (status === null) return { kind: "network", retryable: true, reconfirmHost: false };
  if (status === 400) {
    if (reasonCode === "missing_expected_host_id" || errorCode === "missing_expected_host_id")
      return { kind: "missing_host", retryable: false, reconfirmHost: true };
    return { kind: "bad_request", retryable: false, reconfirmHost: false };
  }
  if (status === 503) {
    if (reasonCode === "host_unverified" || errorCode === "host_unverified")
      return { kind: "host_unverified", retryable: true, reconfirmHost: true };
    return { kind: "network", retryable: true, reconfirmHost: false };
  }
  if (status === 409) {
    return errorCode === "host_changed" || reasonCode === "host_changed"
      ? { kind: "host_changed", retryable: false, reconfirmHost: true }
      : { kind: "conflict", retryable: true, reconfirmHost: false };
  }
  if (status === 404) return { kind: "not_found", retryable: false, reconfirmHost: false };
  if (status === 403) {
    // 后端把「主机不符」也归在 403（老契约）；带 host_changed 原因码时按身份失败
    // 处理——否则它会落进「文件类拒绝」，重试永远失败且没有恢复入口。
    if (errorCode === "host_changed" || reasonCode === "host_changed")
      return { kind: "host_changed", retryable: false, reconfirmHost: true };
    const reason = errorCode;
    const factual = reason === "not_found" || reason === "not_file";
    return { kind: "forbidden", retryable: !factual, reconfirmHost: false };
  }
  // 其余状态（5xx 等）：按通用加载失败处理，重试有意义
  return { kind: "network", retryable: true, reconfirmHost: false };
}

/** 预览缓存键里的「目标帧」：已验证/已冻结主机 + 配对代际 + 工具 + 会话。
 *
 *  C13（评审 Major 3）：A→B 同 URL、同 SID、同路径不得复用 A 的滚动位置与消息地址。
 *  - `hostId`：从消息正文打开用地址里冻结的主机；从文件树打开/重挂恢复用当前
 *    已确认主机（空串 = 尚未确认，此时由配对代际隔离——身份从空到有本身就会推进
 *    代际，缓存自然换代）；
 *  - `epoch`：配对代际是换主机/重配对的单调代际，作为缓存失效边界；旧代际的
 *    迟到回执与滚动采样都不会落进新代际。
 */
function previewFrameKey(
  hostId: string,
  epoch: number,
  session: Session,
  windowIdentity?: string,
  expectedBinding?: string,
  windowReadEpoch?: number
): string {
  return JSON.stringify([
    epoch,
    hostId,
    session.agentType,
    session.id,
    windowIdentity,
    windowIdentity === undefined ? undefined : sessionIdentityKey(session),
    expectedBinding,
    windowReadEpoch,
  ]);
}

/** 滚动锚 key：同一目标帧内的同一文件。阅读位置是「文件属性」——从消息打开还是
 *  从文件树新开都指向同一份内容，恢复位置不会串到别的主机/会话。 */
function previewScrollKey(frameKey: string, filePath: string): string {
  return JSON.stringify([frameKey, filePath]);
}

/** 打开动作的来源（C13 评审 Major 3「区分恢复原预览与树中新开同一文件」）：
 *  - message = 点正文/附件链接（带消息地址）；
 *  - tree    = 从文件看板新开（即使同一路径，也不继承上一次的消息地址）；
 *  - restore = 组件重挂且没有新地址（返回看板再回来）——允许复用记住的地址。 */
export type PreviewOpenSource = "message" | "tree" | "restore";

/** 预览内容滚动位置锚（C13 手机 Back）：按「目标帧 + 文件」保存，模块级内存表——
 *  预览关闭（组件卸载）后返回会话再打开仍能恢复；换主机/换会话不串用。
 *  只存内存：刷新页面后回到顶部是可接受语义（与看板阅读锚点的持久化边界不同）。 */
const previewScrollAnchors = new Map<string, number>();

/** 最近一次「打开某文件时携带的地址」（C13 反向定位）：按「目标帧 + 文件」
 *  记住 messageId/fragment。SessionDetail 的预览地址是局部 state，返回看板重挂后
 *  会丢；记住这一份，重开同一文件时仍能精确反查到点击的那条消息。
 *  只在**消息打开**时写入；从文件树新开同一文件不得用旧消息地址冒充。 */
const previewAddresses = new Map<string, ArtifactAddress>();

/** 测试隔离：清空地址表（与滚动锚同一入口，避免两处忘记）。 */
export function resetPreviewScrollAnchorsForTests(): void {
  previewScrollAnchors.clear();
  previewAddresses.clear();
}

/** 扩展名 → highlight.js 语言（lib/common 子集内的常用项；未命中走自动检测） */
function hljsLanguage(filePath: string): string | undefined {
  const ext = filePath.split(".").pop()?.toLowerCase() ?? "";
  const byExt: Record<string, string> = {
    rs: "rust",
    ts: "typescript",
    tsx: "typescript",
    js: "javascript",
    mjs: "javascript",
    cjs: "javascript",
    jsx: "javascript",
    py: "python",
    go: "go",
    java: "java",
    c: "c",
    h: "c",
    cpp: "cpp",
    cc: "cpp",
    hpp: "cpp",
    css: "css",
    json: "json",
    toml: "ini",
    sh: "bash",
    yaml: "yaml",
    yml: "yaml",
    xml: "xml",
    svg: "xml",
  };
  return byExt[ext];
}

/** 按扩展名高亮纯文本（highlight.js 输出自带 HTML 转义；失败回落纯文本） */
function highlightText(content: string, filePath: string): string {
  try {
    const lang = hljsLanguage(filePath);
    if (lang && hljs.getLanguage(lang)) {
      return hljs.highlight(content, { language: lang, ignoreIllegals: true }).value;
    }
    return hljs.highlightAuto(content).value;
  } catch {
    return ""; // 由调用方回落到 textContent 渲染
  }
}

export default function FilePreview({
  session,
  filePath,
  fragment,
  mediaRefId,
  stagedAttachmentId,
  mode,
  onModeChange,
  onBack,
  fontScale = 1,
  onClose,
  refreshKey = 0,
  onLocate,
  address,
  openFrom,
  windowIdentity,
  expectedBinding,
  windowReadEpoch,
  expectedHostId: frozenHost,
  onFileRejected,
}: FilePreviewProps) {
  // 显式 prop 与会话必须一致，冲突交给文件 API 按无效声明拒绝。
  // DSH 媒体分支按 refId 取，不需要本值。
  const windowIdentityTarget =
    windowIdentity !== undefined &&
    session.windowIdentity !== undefined &&
    windowIdentity !== session.windowIdentity
      ? ""
      : (windowIdentity ?? session.windowIdentity);
  const [result, setState] = useState<LoadState>({ phase: "loading" }); // 手动重试信号（403 时文件可能已被 agent 补写回限内 / 网络恢复后再试）
  const [retryTick, setRetryTick] = useState(0);
  const [hostInvalidated, setHostInvalidated] = useState(false);
  /** C13：重新确认主机的进行态（防重复点击；`/host` 返回身份后才用新身份重试）。 */
  const [reconfirmingHost, setReconfirmingHost] = useState(false);
  /** C13 复审：卸载标志——迟到的 `/host` 回执在组件卸载后不得再落状态。 */
  const unmountedRef = useRef(false);
  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
    };
  }, []);
  const pairingEpoch = useSyncExternalStore(
    subscribePairingEpoch,
    currentPairingEpoch,
    currentPairingEpoch
  );
  // C13：目标帧/打开动作（评审 Major 1/3）。主机身份优先取**地址里冻结的已证目标**
  // （点击时确认的那一台），不再无条件读全局确认缓存；地址没带主机（旧调用/尚未
  // 确认）才回落到当前确认值。帧键 = 代际 + 主机 + 工具 + 会话，缓存重建据此隔离。
  // 地址只有属于**当前会话 + 工具**时才可采信（旧会话/跨工具残留地址不得把预览
  // 指向另一份同名对象——地址里的 session/tool 是它自己的身份声明）。
  const addressInSession =
    address !== undefined &&
    address !== null &&
    address.sessionId === session.id &&
    address.agentType === session.agentType;
  const addressHostId = addressInSession ? (address?.hostId?.trim() ?? "") : "";
  const confirmedHostId = frozenHost ?? currentConfirmedHostId();
  const ownerKey = JSON.stringify([
    pairingEpoch,
    session.agentType,
    session.id,
    windowIdentityTarget,
    expectedBinding,
    windowReadEpoch,
    filePath,
    refreshKey,
  ]);
  const [verifiedHost, setVerifiedHost] = useState<{ owner: string; host: string } | null>(null);
  const conflictingAddress =
    session.agentType === "opencode" &&
    windowIdentityTarget !== undefined &&
    !!address &&
    (!addressInSession ||
      address.path !== filePath ||
      (!!addressHostId && !!confirmedHostId && addressHostId !== confirmedHostId));
  const initialHostForOpen =
    addressHostId || (verifiedHost?.owner === ownerKey ? verifiedHost.host : confirmedHostId);
  const openSource: PreviewOpenSource =
    openFrom ??
    (onBack !== undefined
      ? "tree"
      : addressInSession && address?.messageId
        ? "message"
        : "restore");
  const frameKey = previewFrameKey(
    initialHostForOpen,
    pairingEpoch,
    session,
    windowIdentityTarget,
    expectedBinding,
    windowReadEpoch
  );
  /** 一次「打开动作」的完整身份：帧 + 文件 + 显式重开计数。复核/迟到回执/缓存
   *  只对同一 openActionKey 生效；换文件、换主机代际、再点一次都算新动作。 */
  const openActionKey = JSON.stringify([
    frameKey,
    filePath,
    refreshKey,
    mediaRefId,
    session.dshInstanceId,
    windowIdentityTarget,
  ]);
  /** 本次打开冻结的目标主机（复核采用值或地址冻结值；空串 = 客户端缺证）。 */
  const previewHostRef = useRef<string>(initialHostForOpen);
  /** 最近一次提交的打开动作（layout effect 同步，供异步复核核对所有权）。 */
  const actionKeyRef = useRef<string>(openActionKey);
  const reconfirmSeqRef = useRef(0);
  useLayoutEffect(() => {
    actionKeyRef.current = openActionKey;
    reconfirmSeqRef.current += 1;
    setReconfirmingHost(false);
  }, [openActionKey]);
  // 下行进度（Task 10 §C5）：最新一次进度回调的快照（null = 尚无进度事件——
  // 文本分支 / 流式读不可用时保持旧「加载中…」文案，不显示假数字）
  const [progress, setProgress] = useState<{
    loaded: number;
    total: number | null;
    rateBps: number | null;
  } | null>(null);
  // 速率估算的首个样本（进度回调里取样，渲染期不碰时钟——purity 纪律）
  const firstSampleRef = useRef<TransferSample | null>(null);

  // 源码/渲染双态（M5 B4，线稿 .pv-head seg）：仅 .md 与 .html 出现切换器。
  // 默认口径 = 各自现状延续：.md 默认渲染（现有 markdown 排版显式化）、
  // .html 默认源码（渲染为本次新增能力——沙箱 iframe，见正文分支）
  const lowerPath = filePath.toLowerCase();
  const segKind: "markdown" | "html" | null = lowerPath.endsWith(".md")
    ? "markdown"
    : lowerPath.endsWith(".markdown")
      ? "markdown"
      : lowerPath.endsWith(".html") || lowerPath.endsWith(".htm")
        ? "html"
        : null;
  const [view, setView] = useState<"source" | "render">(
    segKind === "markdown" ? "render" : "source"
  );
  const [largeTextPage, setLargeTextPage] = useState(0);
  useEffect(() => setLargeTextPage(0), [openActionKey]);
  // 换文件回到该扩展名的默认态，避免上一份文件的切换态串场
  useEffect(() => {
    setView(
      filePath.toLowerCase().endsWith(".md") || filePath.toLowerCase().endsWith(".markdown")
        ? "render"
        : "source"
    );
  }, [filePath]);

  // HTML 渲染态缩放（M5 P2-b，虚拟浏览器放缩）：步进 25%、范围 50%–200%。
  // 缩放经注入 srcDoc 的样式生效（html{zoom}），跨文件保留——观感偏好不随文件重置
  const [zoom, setZoom] = useState(1);
  const ZOOM_MIN = 0.5;
  const ZOOM_MAX = 2;
  const ZOOM_STEP = 0.25;
  const clampZoom = (z: number) => Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, z));
  const bumpZoom = (dir: 1 | -1) =>
    setZoom((z) => clampZoom(Math.round((z + dir * ZOOM_STEP) * 100) / 100));

  // 源码档软换行（M5 P2-b）：文档类（md/markdown/txt）源码自动换行——不影响
  // 阅读与实质；代码类保持不换行（横向滚动，保逻辑关系）。业界惯例
  // （GitHub / VSCode 默认口径）
  const docSource = segKind === "markdown" || fileKindOf(filePath) === "doc";

  /** 本次成功落地内容的打开动作（滚动恢复只对同一动作生效——换文件/换代时
   *  旧内容的滚动量不得套到新内容上，即使旧状态还没被 loading 覆盖）。 */
  const [loadedActionKey, setLoadedActionKey] = useState<string | null>(null);
  /** 已成功落地内容的滚动锚键：卸载清理只在「内容确实落地过」时写回，
   *  避免「刚打开还在加载就返回」用 0 覆盖上一次读到的位置。 */
  const loadedAnchorKeyRef = useRef<string | null>(null);

  // C13（评审 Major 1/3）：新的打开动作 = 新目标。重新冻结目标主机（地址里的已证
  // 主机优先），并清掉上一动作的「永久失效」——缺证/换机使旧预览失效，不能连带
  // 让用户下一次打开另一个文件也永远不可用。effect 顺序在拉取 effect 之前：
  // 同一提交里先重置 ref，拉取 effect 再读取（ref 同步、state 异步，见下）。
  const frozenActionKeyRef = useRef<string | null>(null);
  useEffect(() => {
    if (frozenActionKeyRef.current === openActionKey) return;
    frozenActionKeyRef.current = openActionKey;
    previewHostRef.current = initialHostForOpen;
    setHostInvalidated(false);
  }, [openActionKey, initialHostForOpen]);

  // 拉取文件：挂载 / 换文件 / 手动重试 / 显式重新打开（refreshKey）各一次；
  // 图片 object URL 在清理函数里 revoke，防浮窗反复开关泄漏 blob。alive 标记防
  // 卸载后 setState 与迟到响应的 revoke 竞态；AbortSignal 让关闭预览、换文件或
  // 重新打开时中止旧的在途读取（主动取消不显示为加载失败）。
  // 注意：mode（宽窄屏/分屏切换）刻意不在依赖里——布局切换不是一次新的打开。
  useEffect(() => {
    if (hostInvalidated) return;
    if (conflictingAddress) {
      setState({ phase: "error", status: 409, errorData: null });
      return;
    }
    let alive = true;
    let objectUrl: string | null = null;
    const ctrl = new AbortController();
    const actionKey = openActionKey;
    setState({ phase: "loading" });
    setLoadedActionKey(null);
    setProgress(null); // 换文件/重试先清上一份进度（UI 不得串场）
    firstSampleRef.current = null;
    // C13：打开预览时冻结主机身份；请求携带 hostId + 工具类型，后端在 I/O 前校验。
    // 缺证（空串）照实发送——由后端 400 missing_expected_host_id 如实分诊，前端
    // 再经「重新确认主机」取得身份；不伪造、不静默跳过校验。
    const expectedHostId = previewHostRef.current || initialHostForOpen;
    previewHostRef.current = expectedHostId;
    const onProgress = (loaded: number, total: number | null) => {
      if (!alive) return;
      const atMs = Date.now();
      const first = firstSampleRef.current ?? { loaded, atMs };
      firstSampleRef.current = first;
      setProgress({ loaded, total, rateBps: transferRateBps(first, { loaded, atMs }) });
    };
    const read = stagedAttachmentId
      ? fetchStagedAttachmentPreview(session.id, stagedAttachmentId, onProgress, ctrl.signal)
      : mediaRefId
        ? fetchDshMedia(session.dshInstanceId, session.id, mediaRefId, onProgress, ctrl.signal)
        : fetchFile(session.id, filePath, {
            identity: { expectedHostId, agentType: session.agentType },
            onProgress,
            signal: ctrl.signal,
            instanceId: session.dshInstanceId,
            windowIdentity: windowIdentityTarget,
            expectedBinding,
          });
    read
      .then((p) => {
        if (!alive) {
          if (p.kind === "image") URL.revokeObjectURL(p.url); // 迟到的图片响应直接释放
          return;
        }
        if (p.kind === "image") objectUrl = p.url;
        setState({ phase: "ok", payload: p });
        setLoadedActionKey(actionKey);
        loadedAnchorKeyRef.current = previewScrollKey(frameKey, filePath);
      })
      .catch((e: unknown) => {
        if (alive && !ctrl.signal.aborted) {
          if (
            windowIdentityTarget &&
            !stagedAttachmentId &&
            !mediaRefId &&
            e instanceof ApiError &&
            isPairingEpochCurrent(pairingEpoch)
          ) {
            const rejection = fileReadRejection(e.status, e.data);
            if (rejection) onFileRejected?.(rejection);
          }
          setState({
            phase: "error",
            status: e instanceof ApiError ? e.status : null,
            errorData: e instanceof ApiError ? e.data : null,
          });
        }
      });
    return () => {
      alive = false;
      ctrl.abort();
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [
    session.id,
    session.agentType,
    session.dshInstanceId,
    filePath,
    mediaRefId,
    stagedAttachmentId,
    retryTick,
    refreshKey,
    pairingEpoch,
    hostInvalidated,
    conflictingAddress,
    onFileRejected,
    initialHostForOpen,
    openActionKey,
    frameKey,
    windowIdentityTarget,
    expectedBinding,
  ]);

  // 路径末段作标题（分隔符双态：win 反斜杠 / unix 斜杠）
  const baseName = filePath.split(/[\\/]/).pop() || filePath;

  // 已认证请求的 403 响应可携带文件读取原因码；会话 404 与网络异常保留兜底文案。
  const state: LoadState =
    result.phase === "ok" && (loadedActionKey !== openActionKey || conflictingAddress)
      ? LOADING_PREVIEW
      : result;
  const errorReason =
    state.phase === "error"
      ? typeof (state.errorData ?? {})?.error === "string"
        ? ((state.errorData as { error: string }).error as string)
        : null
      : null;

  // 大文本每次只渲染一个纯文本页；完整内容仍保留在载荷中，可逐页继续阅读。
  const largeTextContent =
    state.phase === "ok" &&
    state.payload.kind === "text" &&
    state.payload.content.length > LARGE_TEXT_THRESHOLD_CHARS
      ? state.payload.content
      : null;
  const largeTextPages = useMemo(
    () => (largeTextContent === null ? [] : largeTextPageRanges(largeTextContent)),
    [largeTextContent]
  );
  const largeTextPageCount = largeTextPages.length;
  const largeTextPageIndex = Math.min(largeTextPage, Math.max(0, largeTextPageCount - 1));
  const largeTextRange = largeTextPages[largeTextPageIndex];
  const largeTextChunk = largeTextContent?.slice(largeTextRange?.[0], largeTextRange?.[1]);

  // 正文三分支（M5 B4）：markdown 渲染 / html 沙箱 iframe / 源码高亮。
  // md 在 seg 源码态回落 code 分支；html 渲染态 = 取文本 → 沙箱 iframe
  // （sandbox 仅 allow-scripts、**无** allow-same-origin——脚本可跑但与看板
  // 数据/cookie 完全隔离，线稿既定安全口径）
  const showMarkdown =
    largeTextContent === null &&
    state.phase === "ok" &&
    state.payload.kind === "text" &&
    state.payload.mime === "text/markdown" &&
    !(segKind === "markdown" && view === "source");
  const showHtmlFrame =
    largeTextContent === null &&
    state.phase === "ok" &&
    state.payload.kind === "text" &&
    segKind === "html" &&
    view === "render";

  // C13：失败分诊（400/403/409/503/404 各自可判定；见 classifyPreviewError 文档）。
  const triage =
    state.phase === "error" ? classifyPreviewError(state.status, state.errorData) : null;
  const rejection =
    windowIdentityTarget && state.phase === "error"
      ? fileReadRejection(state.status, state.errorData)
      : null;
  const errorText = (() => {
    if (state.phase !== "error" || triage === null) return "";
    if (rejection) return i18n.t(`mobile.preview.${rejection}`);
    if (windowIdentityTarget && state.status === 503 && errorReason === "OC_READ_BUSY")
      return i18n.t("mobile.preview.errReadBusy");
    // 403 原因分诊文案走 i18n 键（M5 双语）；未列原因保留兜底。
    // D22（2026-11-12 note §三/§六）：sensitive 原因码已随预览目录准入取消退役，
    // 后端不再产生该分支（旧服务端残留值走 errUnpreviewable 兜底）
    if (errorReason === "media_unavailable") return i18n.t("mobile.preview.dshMediaUnavailable");
    if (errorReason === "io") return i18n.t("mobile.preview.errIo");
    if (errorReason === "too_large") return i18n.t("mobile.preview.errTooLarge");
    if (errorReason === "image_dimensions_unknown" || errorReason === "image_pixel_budget")
      return i18n.t("mobile.preview.errImageBudget");
    if (errorReason === "not_found") return i18n.t("mobile.preview.errNotFound");
    if (errorReason === "not_file") return i18n.t("mobile.preview.errNotFile");
    if (errorReason === "permission_denied") return i18n.t("mobile.preview.errPermission");
    if (triage.kind === "not_found") return i18n.t("mobile.preview.errNotFound");
    if (triage.kind === "missing_host") return i18n.t("mobile.preview.errMissingHost");
    if (triage.kind === "host_unverified") return i18n.t("mobile.preview.errHostUnverified");
    if (triage.kind === "bad_request") return i18n.t("mobile.preview.errBadRequest");
    if (triage.kind === "host_changed") return i18n.t("mobile.preview.errHostChanged");
    if (triage.kind === "conflict" && windowIdentityTarget)
      return i18n.t("mobile.preview.errWindowChanged");
    if (state.status === 403) return i18n.t("mobile.preview.errUnpreviewable");
    return i18n.t("mobile.preview.errLoadFailed");
  })();

  /** 重新确认主机：复核结果**只归本次打开动作与当前配对代际所有**。
   *
   * C13（评审 Major 1）：`await` 之后必须丢弃「已卸载 / 已被新一轮重确认取代 /
   * 打开动作已换（换文件、再点一次、换主机代际）」的回执——否则旧 A 预览的回执
   * 会在界面已切到 B 之后到达，污染 B 的重试或失效状态。三重判据：
   * ① request id（同一次打开内的并发复核）；② 打开动作键（文件/帧/重开计数）；
   * ③ 配对代际（跨主机/重配对）。
   *
   * 三种身份结果分开处理（不再把缺证当成换机）：
   * - `/host` 仍给不出身份 → 保持原失败态，**不**置永久失效（服务器稍后可能恢复）；
   * - 本次冻结主机为空（客户端缺证）→ 采用刚取得的身份，仅重读原目标一次；
   * - 冻结主机非空且与复核一致 → 同一目标重读一次；
   * - 冻结主机非空且确实不同 → 旧预览失效（已证换主机，旧目标零重读）。 */
  const reconfirmHost = useCallback(async () => {
    const seq = ++reconfirmSeqRef.current;
    const actionKey = actionKeyRef.current;
    const epoch = currentPairingEpoch();
    const frozenHost = previewHostRef.current;
    setReconfirmingHost(true);
    try {
      const payload = await fetchHost(undefined, { cachePlatform: false });
      // 卸载后迟到的回执：直接丢弃（不 setState / 不推进重试 / 不写全局缓存）
      if (unmountedRef.current) return;
      if (seq !== reconfirmSeqRef.current) return; // 已被更新的一次重确认取代
      if (actionKeyRef.current !== actionKey) return; // 已换文件/再打开：不归本次动作
      if (!isPairingEpochCurrent(epoch)) return; // 已换代：旧回执作废
      const hostId = typeof payload?.host?.hostId === "string" ? payload.host.hostId.trim() : "";
      if (hostId === "") return; // 身份仍未确认：保持原失败态，不伪造恢复、不永久失效
      if (frozenHost !== "" && hostId !== frozenHost) {
        // 已证 A→B：本预览的原始目标在这台主机上不存在，重读只会再失败。
        setHostInvalidated(true);
        setState({ phase: "error", status: 409, errorData: { error: "host_changed" } });
        return;
      }
      // 缺证（冻结为空）→ 采用复核身份；同一身份 → 原样重试。两种情况都只重读
      // 一次原目标（session/tool/path 不变）。
      previewHostRef.current = hostId;
      // 缺证补证后，地址、缓存与读取共用同一个已确认身份。
      if (frozenHost === "") setVerifiedHost({ owner: ownerKey, host: hostId });
      else setRetryTick((t) => t + 1);
    } catch {
      /* 网络异常：保持原失败态，用户可再次点重新确认 */
    } finally {
      if (seq === reconfirmSeqRef.current && !unmountedRef.current) setReconfirmingHost(false);
    }
  }, [ownerKey]);

  // C13：打开未列入文件表的文档时保留足以反查的完整地址（path + fragment +
  // messageId + 节点身份；主机身份优先用地址里冻结的已证目标）。缺省从既有 props
  // 合成，老用法零变化。
  const scrollAnchorKey = previewScrollKey(frameKey, filePath);
  const artifactAddress = useMemo<ArtifactAddress>(() => {
    const base: ArtifactAddress =
      addressInSession && address !== undefined && address !== null
        ? address
        : ({
            sessionId: session.id,
            agentType: session.agentType,
            path: filePath,
          } as ArtifactAddress);
    const merged: ArtifactAddress = { ...base };
    if (!merged.hostId?.trim() && initialHostForOpen !== "") merged.hostId = initialHostForOpen;
    if (merged.fragment === undefined && fragment !== undefined && fragment !== "")
      merged.fragment = fragment;
    return merged;
  }, [
    address,
    addressInSession,
    session.id,
    session.agentType,
    filePath,
    fragment,
    initialHostForOpen,
  ]);

  // C13：记住「打开该文件时携带的地址」——只在**消息打开**时写入（从文件树新开
  // 同一文件不得继承旧消息地址）；重挂（restore）时无 address prop 才回落到记住
  // 的那一份，返回看板再进来仍能精确反查。写入键 = 目标帧 + 文件，跨主机不串。
  useEffect(() => {
    if (openSource !== "message" || !addressInSession || conflictingAddress) return;
    if (
      address !== undefined &&
      address !== null &&
      address.messageId !== undefined &&
      address.messageId !== "" &&
      initialHostForOpen !== ""
    )
      previewAddresses.set(scrollAnchorKey, { ...artifactAddress });
  }, [
    openSource,
    addressInSession,
    address,
    scrollAnchorKey,
    artifactAddress,
    initialHostForOpen,
    conflictingAddress,
  ]);
  /** 反查用地址：props 优先；restore 回落到本次记忆；tree 只用合成的最小地址。 */
  const locateAddress = useMemo<ArtifactAddress>(() => {
    if (addressInSession && address?.messageId !== undefined && address.messageId !== "")
      return artifactAddress;
    // 逐窗显式打开只能认这一次的地址，缺少正式消息 ID 时不可借历史点击。
    const remembered =
      openSource === "tree" || (windowIdentityTarget !== undefined && openSource !== "restore")
        ? undefined
        : previewAddresses.get(scrollAnchorKey);
    if (remembered !== undefined) {
      const merged: ArtifactAddress = { ...remembered };
      if (merged.hostId === undefined && artifactAddress.hostId !== undefined)
        merged.hostId = artifactAddress.hostId;
      if (merged.fragment === undefined && artifactAddress.fragment !== undefined)
        merged.fragment = artifactAddress.fragment;
      if (merged.nodeIdentity === undefined && artifactAddress.nodeIdentity !== undefined)
        merged.nodeIdentity = artifactAddress.nodeIdentity;
      return merged;
    }
    return artifactAddress;
  }, [
    address,
    addressInSession,
    openSource,
    scrollAnchorKey,
    artifactAddress,
    windowIdentityTarget,
  ]);

  // C13 手机 Back：预览内容滚动位置按「目标帧 + 文件」保存/恢复。关闭预览
  // （卸载）时写回最后一次采样；重新打开同一文件时在内容落地后恢复。
  const contentRef = useRef<HTMLDivElement | null>(null);
  const scrollTopRef = useRef(0);
  useEffect(() => {
    const key = scrollAnchorKey;
    // 换文件/换会话/换代：新 key 的采样从 0 起，绝不把上一目标的滚动量记到新目标上
    scrollTopRef.current = 0;
    return () => {
      // 只有内容真正落地过才写回（加载中返回不得用 0 抹掉上次的阅读位置）
      if (loadedAnchorKeyRef.current === key) previewScrollAnchors.set(key, scrollTopRef.current);
    };
  }, [scrollAnchorKey]);
  // 内容落地后恢复：只对本动作真正落地的内容生效（state.phase 为 ok 但内容仍属于
  // 上一动作时不套用新目标的滚动量）。
  useEffect(() => {
    if (state.phase !== "ok" || loadedActionKey !== openActionKey) return;
    const el = contentRef.current;
    if (el === null) return;
    const saved = previewScrollAnchors.get(scrollAnchorKey);
    if (saved !== undefined && saved > 0) {
      el.scrollTop = saved;
      scrollTopRef.current = saved;
    } else if (windowIdentityTarget !== undefined) {
      el.scrollTop = 0;
    }
  }, [state.phase, loadedActionKey, openActionKey, scrollAnchorKey, windowIdentityTarget]);

  // 高亮 HTML 只在内容变化时重算；大文本走纯文本分页，绝不整篇高亮。
  // markdown 渲染态不需要高亮产物，跳过（既有优化，随分支条件同步）
  const highlighted = useMemo(() => {
    if (largeTextContent !== null) return null;
    if (state.phase !== "ok" || state.payload.kind !== "text") return null;
    if (showMarkdown) return null;
    return highlightText(state.payload.content, filePath);
  }, [state, filePath, showMarkdown, largeTextContent]);

  // 加载态派生量（渲染期纯计算，不碰时钟；各只算一次——百分比与剩余时间文案
  // 在文本行与进度条两处共用）。total 未知（隧道不透传 content-length）→
  // 百分比为 null，渲染侧据此不显示百分比与进度条（不编假数字，§C5 硬要求）
  const progressTotal = progress?.total ?? null;
  const progressPercent =
    progress && progressTotal !== null
      ? Math.min(100, Math.floor((progress.loaded / progressTotal) * 100))
      : null;
  const progressEta = progress
    ? etaRemainingText(progress.loaded, progressTotal, progress.rateBps)
    : null;

  return (
    <section
      data-testid="file-preview"
      data-mode={mode}
      data-artifact-message-id={conflictingAddress ? undefined : locateAddress.messageId}
      data-artifact-path={artifactAddress.path}
      aria-label={i18n.t("mobile.preview.aria", { name: baseName })}
      className="flex h-full min-h-0 flex-col bg-[var(--pg)]"
    >
      <header className="flex shrink-0 items-center gap-2 border-b border-[var(--cb)] px-3 py-2">
        {/* 返回文件列表（M3+）：仅从面板进入时出现 */}
        {onBack && (
          <button
            type="button"
            data-testid="preview-back-list"
            aria-label={i18n.t("mobile.preview.backToList")}
            onClick={onBack}
            className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
          >
            <ArrowLeft size={16} />
          </button>
        )}
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-[var(--tx)]">
          {baseName}
        </span>
        {/* 定位最近正文引用（Task 7）：与文件池来源按钮同一有界查找；窄屏会先切回消息区。
            C13：把本预览的完整地址（含 messageId/fragment）一并交给调用方 */}
        {onLocate &&
          !rejection &&
          !conflictingAddress &&
          !hostInvalidated &&
          triage?.kind !== "host_changed" && (
            <button
              type="button"
              data-testid="preview-locate"
              aria-label={i18n.t("mobile.artifacts.locate.action")}
              title={i18n.t("mobile.artifacts.locate.action")}
              onClick={() => onLocate(locateAddress)}
              className="shrink-0 rounded-full border border-[var(--cb)] p-1 text-[var(--mut)] hover:bg-[var(--cb)] hover:text-[var(--tx)] dark:hover:bg-[var(--btnp)]"
            >
              <Crosshair size={14} />
            </button>
          )}
        {/* C13：失败可分诊——只有 triage 允许时才给普通重试 */}
        {state.phase === "error" && !rejection && triage?.retryable === true && (
          <button
            type="button"
            data-testid="preview-retry"
            onClick={() => setRetryTick((t) => t + 1)}
            className="shrink-0 rounded-md bg-[var(--cb)] px-2 py-1 text-xs text-[var(--tx)]"
          >
            {i18n.t("mobile.preview.retry")}
          </button>
        )}
        {/* C13：身份类失败（400/409 host_changed）→ 重新确认主机，成功才用新身份重读 */}
        {state.phase === "error" &&
          !rejection &&
          triage?.reconfirmHost === true &&
          !hostInvalidated && (
            <button
              type="button"
              data-testid="preview-reconfirm-host"
              disabled={reconfirmingHost}
              onClick={() => void reconfirmHost()}
              className="shrink-0 rounded-md bg-[var(--btnp)] px-2 py-1 text-xs text-[var(--btnpt)] disabled:opacity-60"
            >
              {i18n.t("mobile.preview.confirmHostAgain")}
            </button>
          )}
        {/* 布局切换控件（Bug 2，M3 验收）：T1 后切换器唯一实例在 SessionDetail 顶栏
            sheet bar（S5 裁决）——本控件仅 onModeChange 被显式传入时渲染
            （直接用法/既有测试场景），SessionDetail 不再传 */}
        {onModeChange && (
          <PreviewModeSwitcher mode={mode} onChange={onModeChange} testIdPrefix="preview-toggle" />
        )}
        {/* 源码/渲染 seg（M5 B4，线稿 .pv-head）：仅 .md 与 .html 出现（文本加载后）。
            渲染态（iframe）下保持在场——它是切回源码的唯一入口 */}
        {segKind !== null &&
          largeTextContent === null &&
          state.phase === "ok" &&
          state.payload.kind === "text" && (
            <span
              role="group"
              aria-label={i18n.t("mobile.preview.segAria")}
              data-testid="preview-seg"
              className="flex shrink-0 overflow-hidden rounded-lg border border-[var(--cb)]"
            >
              <button
                type="button"
                data-testid="preview-seg-source"
                aria-pressed={view === "source"}
                onClick={() => setView("source")}
                className={`px-2.5 py-1 text-xs ${
                  view === "source"
                    ? "bg-[var(--btnp)] text-[var(--btnpt)]"
                    : "text-[var(--mut)] hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
                }`}
              >
                {i18n.t("mobile.preview.source")}
              </button>
              <button
                type="button"
                data-testid="preview-seg-render"
                aria-pressed={view === "render"}
                onClick={() => setView("render")}
                className={`px-2.5 py-1 text-xs ${
                  view === "render"
                    ? "bg-[var(--btnp)] text-[var(--btnpt)]"
                    : "text-[var(--mut)] hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
                }`}
              >
                {i18n.t("mobile.preview.render")}
              </button>
            </span>
          )}
        {/* 缩放控件（M5 P2-b）：仅 HTML 渲染态出现——虚拟浏览器放缩 */}
        {showHtmlFrame && (
          <span
            role="group"
            aria-label={i18n.t("mobile.preview.zoomAria")}
            data-testid="preview-zoom"
            className="flex shrink-0 items-center overflow-hidden rounded-lg border border-[var(--cb)]"
          >
            <button
              type="button"
              data-testid="preview-zoom-out"
              aria-label={i18n.t("mobile.preview.zoomOut")}
              onClick={() => bumpZoom(-1)}
              className="px-2 py-1 text-xs text-[var(--mut)] hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
            >
              −
            </button>
            <button
              type="button"
              data-testid="preview-zoom-reset"
              aria-label={i18n.t("mobile.preview.zoomReset")}
              onClick={() => setZoom(1)}
              className="border-x border-[var(--cb)] px-1.5 py-1 text-[10px] text-[var(--mut)] hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
            >
              {Math.round(zoom * 100)}%
            </button>
            <button
              type="button"
              data-testid="preview-zoom-in"
              aria-label={i18n.t("mobile.preview.zoomIn")}
              onClick={() => bumpZoom(1)}
              className="px-2 py-1 text-xs text-[var(--mut)] hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
            >
              ＋
            </button>
          </span>
        )}
        {/* S5 唯一实例裁决：SessionDetail 不传 onClose（关闭钮在顶栏 sheet bar），
            此处仅在直接用法/既有测试传值时渲染 */}
        {onClose && (
          <button
            type="button"
            data-testid="preview-close"
            aria-label={i18n.t("mobile.preview.close")}
            onClick={onClose}
            className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
          >
            <X size={16} />
          </button>
        )}
      </header>
      <div
        ref={contentRef}
        data-testid="preview-content"
        data-font-scale={fontScale}
        className="min-h-0 flex-1 overflow-auto p-3"
        onScroll={(event) => {
          // C13 手机 Back：持续采样（不节流——纯数字赋值，卸载时已是最新值）
          scrollTopRef.current = event.currentTarget.scrollTop;
        }}
      >
        {fragment && (
          <p
            data-testid="preview-fragment-notice"
            role="status"
            className="mb-2 text-sm text-[var(--mut)]"
          >
            {i18n.t("mobile.preview.fragmentUnsupported", {
              fragment,
              defaultValue: "Anchor #{{fragment}} cannot be located in this preview.",
            })}
          </p>
        )}
        {/* 加载态（Task 10 §C5）：有进度事件 → 已传字节 + 百分比（有 total 才显示，
            隧道不透传 content-length 时 total=null——只显示已传字节，不编假百分比）
            + 预估剩余（速率可估才显示）+ 细进度条（同条件）。纯文件加载进度条，
            与线稿 .upl/.pbar 同布局 */}
        {state.phase === "loading" && (
          <div data-testid="preview-progress">
            <div className="flex items-center justify-between gap-2 text-sm text-[var(--mut)]">
              <span>{i18n.t("mobile.detail.loading")}</span>
              {progress && (
                <span data-testid="preview-progress-text" className="text-xs tabular-nums">
                  {i18n.t("mobile.preview.uploaded", { bytes: formatBytes(progress.loaded) })}
                  {progressTotal !== null &&
                    progressPercent !== null &&
                    ` / ${formatBytes(progressTotal)} · ${progressPercent}%`}
                  {progressEta !== null && ` · ${progressEta}`}
                </span>
              )}
            </div>
            {progressPercent !== null && (
              <div className="mt-1 h-1.5 overflow-hidden rounded-full bg-[var(--cb)]">
                <div
                  data-testid="preview-progress-bar"
                  className="h-full rounded-full bg-[var(--btnp)]"
                  style={{ width: `${progressPercent}%` }}
                />
              </div>
            )}
          </div>
        )}
        {/* C13：身份类失败引导（400 / 409 host_changed）——不是「刷新整个页面」这一
            唯一出口：页头「重新确认主机」可用新身份原地重读，刷新仍在场供旧页兜底 */}
        {state.phase === "error" &&
          !rejection &&
          triage?.reconfirmHost === true &&
          !hostInvalidated && (
            <div data-testid="preview-identity-recovery" role="status" className="mb-2 text-sm">
              <p>{i18n.t("mobile.preview.identityRecovery")}</p>
              <button type="button" className="underline" onClick={() => window.location.reload()}>
                {i18n.t("mobile.preview.refreshPage")}
              </button>
            </div>
          )}
        {hostInvalidated && (
          <div className="flex flex-wrap items-center gap-2">
            <p className="text-sm text-rose-600 dark:text-rose-400">
              {i18n.t("mobile.preview.hostInvalidated")}
            </p>
            <button type="button" className="underline" onClick={() => window.location.reload()}>
              {i18n.t("mobile.preview.refreshPage")}
            </button>
          </div>
        )}
        {/* C13 复审：失效态与通用错误块互斥——否则会同时出现「请重新确认主机」
            文案（按钮已按 !hostInvalidated 隐藏）和失效说明，自相矛盾。 */}
        {state.phase === "error" && !hostInvalidated && (
          <p
            data-testid="preview-error"
            data-failure-kind={triage?.kind ?? "network"}
            className="text-sm text-rose-600 dark:text-rose-400"
          >
            {/* M5 P2-a：403 带后端结构化原因码，按原因分診排障文案（已过闸设备可见）；
                C13：400/409/404 各自有类别属性，供分诊与回归断言 */}
            {errorText}
          </p>
        )}
        {state.phase === "ok" && state.payload.kind === "image" && (
          <img
            data-testid="preview-image"
            src={state.payload.url}
            alt={baseName}
            className="max-w-full"
          />
        )}
        {state.phase === "ok" && state.payload.kind === "unsupported" && (
          <p data-testid="preview-unsupported" className="text-sm text-[var(--mut)]">
            {i18n.t("mobile.preview.tiffUnsupported", {
              defaultValue: "TIFF file identified; inline preview is not supported.",
            })}
          </p>
        )}
        {largeTextContent !== null && largeTextChunk !== undefined && (
          <div data-testid="preview-large-text">
            <div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-[var(--mut)]">
              <span data-testid="preview-large-text-page">
                {i18n.t("mobile.preview.largeTextPage", {
                  current: largeTextPageIndex + 1,
                  total: largeTextPageCount,
                  defaultValue: "Page {{current}} / {{total}}",
                })}
              </span>
              <button
                type="button"
                data-testid="preview-large-text-prev"
                disabled={largeTextPageIndex === 0}
                onClick={() => {
                  setLargeTextPage(Math.max(0, largeTextPageIndex - 1));
                  if (contentRef.current) contentRef.current.scrollTop = 0;
                  scrollTopRef.current = 0;
                }}
                className="rounded border border-[var(--cb)] px-2 py-1 disabled:opacity-40"
              >
                {i18n.t("mobile.preview.largeTextPrevious", { defaultValue: "Previous" })}
              </button>
              <button
                type="button"
                data-testid="preview-large-text-next"
                disabled={largeTextPageIndex + 1 >= largeTextPageCount}
                onClick={() => {
                  setLargeTextPage(Math.min(largeTextPageCount - 1, largeTextPageIndex + 1));
                  if (contentRef.current) contentRef.current.scrollTop = 0;
                  scrollTopRef.current = 0;
                }}
                className="rounded border border-[var(--cb)] px-2 py-1 disabled:opacity-40"
              >
                {i18n.t("mobile.preview.largeTextNext", { defaultValue: "Continue reading" })}
              </button>
            </div>
            <pre
              data-testid="preview-large-text-chunk"
              className="overflow-auto rounded-lg bg-[var(--cbg)] p-3 text-xs break-words whitespace-pre-wrap"
            >
              <code>{largeTextChunk}</code>
            </pre>
          </div>
        )}
        {showHtmlFrame && (
          <iframe
            data-testid="preview-html-frame"
            title={i18n.t("mobile.preview.renderTitle", { name: baseName })}
            /* 沙箱仅 allow-scripts（无 allow-same-origin）：渲染态可跑脚本，
             * 但与看板数据、cookie、storage 完全隔离（M5 线稿既定安全口径）。
             * 缩放（M5 P2-b）：注入 html{zoom} 样式实现放缩——内容自带样式表的
             * body 级规则不会覆盖 html 层 zoom */
            sandbox="allow-scripts"
            srcDoc={`<style>html{zoom:${zoom}}</style>${
              state.phase === "ok" && state.payload.kind === "text" ? state.payload.content : ""
            }`}
            className="h-full min-h-[320px] w-full rounded-lg border border-[var(--cb)] bg-[var(--cbg)]"
          />
        )}
        {showMarkdown && (
          <div data-testid="preview-markdown" className="md-body text-sm">
            <ReactMarkdown remarkPlugins={[remarkGfm]}>
              {state.phase === "ok" && state.payload.kind === "text" ? state.payload.content : ""}
            </ReactMarkdown>
          </div>
        )}
        {largeTextContent === null &&
          !showMarkdown &&
          !showHtmlFrame &&
          state.phase === "ok" &&
          state.payload.kind === "text" && (
            <pre
              data-testid="preview-code"
              className={
                // 源码档软换行（M5 P2-b）：文档类（md/txt）自动换行不影响阅读；
                // 代码类保持不换行（横向滚动，保逻辑关系与缩进层级）
                docSource
                  ? "rounded-lg bg-[var(--cbg)] p-3 text-xs break-words whitespace-pre-wrap"
                  : "overflow-auto rounded-lg bg-[var(--cbg)] p-3 text-xs"
              }
            >
              {highlighted ? (
                // highlight.js 输出已转义；.hljs 供 mobile.css 双态主题着色
                <code className="hljs" dangerouslySetInnerHTML={{ __html: highlighted }} />
              ) : (
                // 高亮失败 / 空内容 → 纯文本回落（textContent 渲染，零注入面）
                <code className="hljs">{state.payload.content}</code>
              )}
            </pre>
          )}
      </div>
    </section>
  );
}
