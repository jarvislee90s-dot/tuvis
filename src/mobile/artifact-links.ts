// 任务 7：文件身份关联与“最近一次可识别引用”（纯函数，无 React / DOM 依赖）。
//
// 职责边界（spec §4.2 / §4.4）：
// - `findLastFileReference`：**单页**内从新到旧匹配引用。结构化附件按 `fileKey`
//   匹配；正文只认既有 Markdown 链接器（`linkifyMarkdownSegments` + 已知路径集）已能识别的文件段，
//   经已知 `fileEntries` 映射到 `fileKey`——不从正文抽新路径、不按 basename 猜身份、
//   不猜别名。同消息多处命中取最后一个节点（正文节点在前、附件节点在后，与消息
//   DOM 顺序一致），同文件跨消息取最近消息。
// - `buildArtifactFileView`：后端文件条目优先；只给缺失的结构化引用补条目。已有
//   条目的 `origin` / `modified` **原样保留**（弱来源不覆盖强来源、写过不撤销已修改；
//   附件不提升写来源、不撤销 `modified`）。缺失条目来源映射（spec §4.4）：
//   用户附件 → user、查看 → tool_read、文件修改与生成图 → session_artifact；
//   `modified` **恒为 false**。合成行因此刻意偏离后端不变量
//   `modified == (origin == ToolWrite)`：来源是「来源类别」，不是「写盘成功」声明；
//   本轮没有任何 `fileChange` 已完成的证据（状态枚举未实测），所以
//   `(session_artifact, false)` 的修改类含义是「修改类引用、无完成证据」，原始
//   `sourceStatus` / `changeKind` 仍逐字展示，不凭来源名称虚构成功写盘。既有后端
//   条目一律不提升、不撤销。外链 `external_image` 永不进入本地文件池。
// - 排序：本次传入范围内有引用证据的条目按最近引用倒序；其余既有条目随后保持后端
//   相对顺序。补充条目参与同一排序。**不把 IPC 消息顺序写成 `lastSeq`**（补充条目
//   的 `lastSeq` 取 0 这一中性占位，不参与排序，也不使用负数）。
import type { ArtifactSource, ProjectedArtifact, ProjectedMessage } from "./codexIpcApi";
import type { SessionFileEntry } from "./api";
import { linkifySegments, markdownDocumentLinks, sortedPaths } from "./message-render";
import {
  artifactOpenPath,
  buildArtifactMessageContexts,
  capArtifactSummary,
  type ArtifactMessageContext,
} from "./ProjectedArtifacts";

/** 定位目标：文件身份键优先；旧载荷/未知来源可只有路径（此时按路径匹配）。 */
export interface ArtifactJumpTarget {
  /** 关联键（`SessionFileEntry.fileKey` / `ProjectedArtifact.fileKey` 同口径）。 */
  fileKey: string | null;
  /** 展示/匹配用路径（未知来源也能发起查找；不预造 messageId）。 */
  path: string;
  /** C13：点击时捕获的消息身份。给出时只在这条消息内找引用——打开「未列入
   *  /session-files」的文档后，反向搜索不会退化成「最近一次同路径引用」。 */
  messageId?: string | null;
  /** C13：同一消息内同一路径的多个片段必须能各自定位（评审：原生要区分「同消息
   *  同文件不同片段」）。给出时先在目标消息内找**该片段**的引用节点；该消息里
   *  确实没有这个片段时才退回「同消息同文件的最后一个引用」——退化只发生在
   *  messageId 已限定到单条消息的前提下，不跨消息猜。
   *  未给 messageId 时片段不参与匹配（跨消息的片段无法安全消歧）。 */
  fragment?: string | null;
  /** C13：结构化附件节点身份（同一文件在同一消息里有多个附件节点时区分）。
   *  只在 messageId 已限定时参与匹配。 */
  nodeIdentity?: ArtifactNodeIdentity | null;
}

/** 行范围（`path:12-20` 一类定位）；只作为地址的一部分，不参与同目标判等。 */
export interface ArtifactLineRange {
  start: number;
  end: number;
}

/**
 * **C13：点击与反查共用的单一文件地址表示。**
 *
 * 一次「打开文件」的知识 = 会话身份 + 工具 + 主机（可缺，确认后补）+ 路径 +
 * 可选片段/行范围 + 触发它的消息。点击侧（message-render）与反查侧（SessionDetail
 * 的通用详情/定位）都只认这一个形状，不再各用各的 path/fragment/query。
 *
 * **T09/T13 共享格式（先对齐再接线）**：字段语义与 `formatArtifactHref` 的
 * 查询串一一对应（session_id / agent_type / host_id / path / fragment /
 * message_id / lines / node_kind+artifact_id+node_index）。新增「节点身份」或
 * 「已证目标」时只扩展本接口与编解码，详情侧不要再另造地址形状。
 *
 * 语义边界：
 * - `fragment` 是同一文件内的定位锚点，**不参与同目标判等**（带与不带锚点仍是
 *   同一目标；不同锚点也是同一目标）；它参与**反查定位**（同消息内选到点中的
 *   那一处节点，见 `ArtifactJumpTarget.fragment`）；
 * - `messageId` 参与判等：两侧都给出且不同 → 明确不是同一目标；一侧缺省时按
 *   已确认的一方为准（旧调用方没有消息身份，不得因此把目标判成不同）；
 * - `hostId` 同规则（两侧都有且不同 = 换主机，明确不同目标）；
 * - `nodeIdentity` 只描述「同一目标内的哪个引用节点」，**不参与判等**
 *   （同一文件同一消息的不同节点仍是同一目标）；用于反查时精确到节点。
 */
export interface ArtifactAddress {
  sessionId: string;
  agentType: string;
  /** 打开时冻结的主机身份；缺省 = 尚未确认（由调用方在请求前补当前确认值）。 */
  hostId?: string;
  path: string;
  fragment?: string;
  messageId?: string;
  lineRange?: ArtifactLineRange;
  /** C13：同消息同文件多节点（尤其不同片段）时区分「点的是哪一处」。 */
  nodeIdentity?: ArtifactNodeIdentity;
}

/** C13：同一条消息内「哪个引用节点」的身份。 */
export interface ArtifactNodeIdentity {
  /** artifact = 结构化附件节点；body = 正文 Markdown/链接化节点。 */
  kind: "artifact" | "body";
  /** kind=artifact：附件节点 id（DOM `data-artifact-id`）。 */
  artifactId?: string;
  /** kind=body：本次消息内引用节点序号（0 起，正文节点在前、附件在后）。
   *  只用于 DOM 选择与同片段多节点消歧，不参与目标判等。 */
  nodeIndex?: number;
}

/** 地址里的「已证目标」部分（会话 + 工具 + 主机；主机缺省 = 尚未确认）。 */
export interface ArtifactTargetIdentity {
  sessionId: string;
  agentType: string;
  hostId?: string;
}

/** 从完整地址取目标身份（反查与预览复核共用，禁止各处再拆字段）。 */
export function artifactTargetOf(address: ArtifactAddress): ArtifactTargetIdentity {
  const target: ArtifactTargetIdentity = {
    sessionId: address.sessionId,
    agentType: address.agentType,
  };
  if (address.hostId !== undefined && address.hostId !== "") target.hostId = address.hostId;
  return target;
}

/**
 * 地址是否仍属于「当前这一帧」（会话 + 工具一致；地址带主机时还必须与当前
 * 已证主机一致）。缺主机 = 点击时尚未确认，允许由 `/file` 的冻结复核补证——
 * 不因为「当时没有 host」把合法地址永久判死。
 */
export function artifactAddressInFrame(
  address: ArtifactAddress,
  frame: ArtifactTargetIdentity
): boolean {
  if (address.sessionId !== frame.sessionId) return false;
  if (address.agentType !== frame.agentType) return false;
  const addressHost = address.hostId?.trim() ?? "";
  if (addressHost === "") return true;
  return addressHost === (frame.hostId?.trim() ?? "");
}

/** C13：从完整地址构造反查目标（点击侧与反查侧共用同一份字段映射）。
 *  结构化条目的 `fileKey` 由调用方按当前文件表补——地址不携带文件表身份
 *  （未列入文件表的文档本来就没有键，不预造）。 */
export function artifactJumpTargetOf(
  address: ArtifactAddress,
  fileKey: string | null = null
): ArtifactJumpTarget {
  return {
    fileKey,
    path: address.path,
    messageId: address.messageId ?? null,
    fragment: address.fragment ?? null,
    nodeIdentity: address.nodeIdentity ?? null,
  };
}

/** 地址序列化协议：`tuvis-artifact://file?...`（全部字段进查询串，路径里的
 *  `#` / `?` / `%` 不被当成分隔符截断）。 */
const ARTIFACT_HREF_PROTOCOL = "tuvis-artifact:";
const ARTIFACT_HREF_HOST = "file";

/** 把地址编码成可存储/可往返的 href。字段顺序固定，便于日志与快照比对。 */
export function formatArtifactHref(address: ArtifactAddress): string {
  const params = new URLSearchParams();
  params.set("session_id", address.sessionId);
  params.set("agent_type", address.agentType);
  if (address.hostId !== undefined && address.hostId !== "") params.set("host_id", address.hostId);
  params.set("path", address.path);
  if (address.fragment !== undefined && address.fragment !== "")
    params.set("fragment", address.fragment);
  if (address.messageId !== undefined && address.messageId !== "")
    params.set("message_id", address.messageId);
  if (address.lineRange !== undefined)
    params.set("lines", `${address.lineRange.start}-${address.lineRange.end}`);
  if (address.nodeIdentity !== undefined) {
    params.set("node_kind", address.nodeIdentity.kind);
    if (address.nodeIdentity.artifactId !== undefined && address.nodeIdentity.artifactId !== "")
      params.set("artifact_id", address.nodeIdentity.artifactId);
    if (address.nodeIdentity.nodeIndex !== undefined)
      params.set("node_index", String(address.nodeIdentity.nodeIndex));
  }
  return `${ARTIFACT_HREF_PROTOCOL}//${ARTIFACT_HREF_HOST}?${params.toString()}`;
}

/** 解析 `formatArtifactHref` 的产物；协议/宿主/必填字段不合法 → null（不猜）。 */
export function parseArtifactHref(href: string): ArtifactAddress | null {
  if (typeof href !== "string" || !href.startsWith(ARTIFACT_HREF_PROTOCOL)) return null;
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return null;
  }
  if (url.protocol !== ARTIFACT_HREF_PROTOCOL || url.host !== ARTIFACT_HREF_HOST) return null;
  const sessionId = url.searchParams.get("session_id")?.trim() ?? "";
  const agentType = url.searchParams.get("agent_type")?.trim() ?? "";
  const path = url.searchParams.get("path") ?? "";
  if (sessionId === "" || agentType === "" || path === "") return null;
  const hostId = url.searchParams.get("host_id")?.trim() ?? "";
  const fragment = url.searchParams.get("fragment") ?? "";
  const messageId = url.searchParams.get("message_id") ?? "";
  const lines = url.searchParams.get("lines");
  let lineRange: ArtifactLineRange | undefined;
  if (lines !== null && lines !== "") {
    const match = /^(\d+)-(\d+)$/.exec(lines);
    if (match === null) return null;
    const start = Number(match[1]);
    const end = Number(match[2]);
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start <= 0 || end < start)
      return null;
    lineRange = { start, end };
  }
  const address: ArtifactAddress = { sessionId, agentType, path };
  if (hostId !== "") address.hostId = hostId;
  if (fragment !== "") address.fragment = fragment;
  if (messageId !== "") address.messageId = messageId;
  if (lineRange !== undefined) address.lineRange = lineRange;
  // 节点身份：只接受已知 kind；未知 kind 视为外部脏数据——丢弃该字段，
  // 不据此猜节点（其余地址字段仍然有效）。
  const nodeKind = url.searchParams.get("node_kind");
  if (nodeKind === "artifact" || nodeKind === "body") {
    const artifactId = url.searchParams.get("artifact_id") ?? "";
    const rawIndex = url.searchParams.get("node_index");
    const nodeIdentity: ArtifactNodeIdentity = { kind: nodeKind };
    if (artifactId !== "") nodeIdentity.artifactId = artifactId;
    if (rawIndex !== null && rawIndex !== "") {
      const index = Number(rawIndex);
      if (Number.isSafeInteger(index) && index >= 0) nodeIdentity.nodeIndex = index;
    }
    address.nodeIdentity = nodeIdentity;
  }
  return address;
}

/**
 * 两个地址是否指向同一阅读目标（fragment、行范围与节点身份不参与；会话/工具/
 * 路径必须相同；主机与消息两侧都给出时也必须相同）。旧地址把锚点内嵌在 path 里
 * （`path#frag`）时按对方已知 fragment 归一，避免升级前的地址被判成不同文件。
 *
 * 注意：`fragment`/`nodeIdentity` 是「目标内的哪一处」，不是「哪个目标」——
 * 同一条消息里同一文件的第二个片段仍是同一目标，只影响反查定位的精确节点。
 */
export function sameArtifactTarget(a: ArtifactAddress, b: ArtifactAddress): boolean {
  if (a.sessionId !== b.sessionId) return false;
  if (a.agentType !== b.agentType) return false;
  if (a.hostId !== undefined && b.hostId !== undefined && a.hostId !== b.hostId) return false;
  if (a.messageId !== undefined && b.messageId !== undefined && a.messageId !== b.messageId)
    return false;
  if (a.path === b.path) return true;
  if (b.fragment !== undefined && a.path === `${b.path}#${b.fragment}`) return true;
  if (a.fragment !== undefined && b.path === `${a.path}#${a.fragment}`) return true;
  return false;
}

/** 单页命中：定位到哪条消息的哪个节点。 */
export interface FileReferenceHit {
  messageId: string;
  /** artifact = 结构化附件节点；body = 既有链接器产出的正文文件链接节点。 */
  via: "artifact" | "body";
  /** 附件节点身份（via=artifact 时非 null，用于 DOM 定位）。 */
  artifactId: string | null;
  /** 正文链接路径（via=body 时非 null，用于 DOM 定位）。 */
  path: string | null;
  /** 消息内引用节点序号（0 起；正文节点在前、附件节点在后）。 */
  nodeIndex: number;
  /** 命中的正文链接片段（无则 null）。C13：同一消息同一路径两处不同片段时，
   *  调用方按它把高亮落到点中的那一处（DOM 需带片段属性，见 T12/T13 接线清单）。 */
  fragment: string | null;
}

/** 范围内的一条引用（`buildArtifactFileView` 的排序/来源依据）。 */
export interface ArtifactFileReference {
  messageId: string;
  /** canonical 消息位置（越大越新；仅本次传入范围，不跨页比较）。 */
  messageIndex: number;
  /** 消息内节点序号（越大越靠后）。 */
  nodeIndex: number;
  via: "artifact" | "body";
  artifactId: string | null;
  path: string | null;
  fileKey: string | null;
  /** 正文链接片段（无则 null）。C13：同消息同文件不同片段的反查依据，
   *  只参与「已限定到单条消息」的精确匹配，不改文件目标判等。 */
  fragment: string | null;
}

/** 文件面板消费的合并视图条目：既有后端字段 + 引用证据。 */
export interface ArtifactFileEntry extends SessionFileEntry {
  /** 最近一次**结构化引用**的来源（无结构化引用 → null）；只作行为标签。 */
  artifactSource: ArtifactSource | null;
  /** 最近一次结构化引用的原始状态标量（不映射为成功/失败，原样展示）。 */
  sourceStatus: string | null;
  /** 最近一次结构化引用的原始变更类型标量（原样展示，不猜 add/modify/delete）。 */
  changeKind: string | null;
  /** 来源摘要（同回合附件前最近非空用户消息优先，其次附件摘要；≤24 字）：
   *  无结构化引用证据的后端行保持 null。 */
  summary: string | null;
  /** 本次范围内的最近引用（无引用证据 → null）。 */
  lastReference: ArtifactFileReference | null;
}

/** 来源优先级（与后端 `FileOrigin::rank` 同序）：session_artifact < user < tool_read < tool_write。 */
const ORIGIN_RANK: Record<NonNullable<SessionFileEntry["origin"]>, number> = {
  session_artifact: 0,
  user: 1,
  tool_read: 2,
  tool_write: 3,
};

/** 附件来源 → 文件池来源池（spec §4.4；外链 image_url 已被排除，不参与）。
 *
 *  `file_change` 只映射到中性来源：来源类别说明「这是修改类引用」，**不是**「写盘
 *  已完成」。批准计划任务 7 要求「只有证据证明修改已完成才提升写来源和 `modified`」，
 *  而 fileChange 的状态枚举尚未实测（见
 *  `docs/engineering/evidence/codex-desktop-ipc/2026-10-20-codex-artifact-field-evidence.md`），
 *  没有可用的完成证据 → 一律不进入「工具读写」池。真实来源与原始状态仍由
 *  `artifactSource` / `sourceStatus` 如实展示，信息不丢。 */
const SOURCE_ORIGIN: Record<ArtifactSource, NonNullable<SessionFileEntry["origin"]>> = {
  local_image: "user",
  mention: "user",
  image_view: "tool_read",
  file_change: "session_artifact",
  image_generation: "session_artifact",
  image_url: "session_artifact",
};

/**
 * fileChange 的「已完成」状态白名单。**当前刻意留空**：该枚举只有字段名有静态
 * 证据、取值未实测，猜一个值就等于凭来源名称虚构成功写盘（R3 的原错）。
 * 取证后只在这里加值即可恢复写池提升，不需要新增产品枚举。
 */
const CHANGE_COMPLETED_STATUSES: ReadonlySet<string> = new Set<string>();

/** 修改类附件是否有「已完成」证据（决定是否提升写来源与 `modified`）。 */
function changeCompleted(artifact: ProjectedArtifact): boolean {
  if (artifact.source !== "file_change") return false;
  if (artifact.sourceStatus === null) return false;
  return CHANGE_COMPLETED_STATUSES.has(artifact.sourceStatus);
}

/** 附件来源 → 本次来源池。写来源只在有完成证据时提升。 */
function originOf(artifact: ProjectedArtifact): NonNullable<SessionFileEntry["origin"]> {
  if (artifact.source === "file_change" && changeCompleted(artifact)) return "tool_write";
  return SOURCE_ORIGIN[artifact.source];
}

/** 结构化附件是否能作为本地文件池/引用节点：外链永不进入；其余需有键或路径。 */
function isLocalArtifact(artifact: ProjectedArtifact): boolean {
  if (artifact.kind === "external_image") return false;
  return artifact.fileKey !== null || (artifact.path !== null && artifact.path !== "");
}

/** 附件引用节点（含池条目可行性需要的可打开性判定）。 */
interface ArtifactNode {
  artifact: ProjectedArtifact;
  /** 可按当前规则打开（`artifactOpenPath`）——只有可打开引用能给缺失文件补条目。 */
  openable: boolean;
}

/** 收集页内引用：canonical 旧→新；同消息内正文节点在前、附件节点在后。
 *
 *  `includeUnlisted`（C13）：正文里合法但尚未列入 `/session-files` 的文档链接是否
 *  也算引用。反向定位必须算（否则「能打开、搜不到」）；文件池建行不算（没有文件
 *  表条目就不该凭空出现一行）。 */
function collectReferences(
  messages: readonly ProjectedMessage[],
  entries: readonly SessionFileEntry[],
  projectPath?: string,
  includeUnlisted = false
): ArtifactFileReference[] {
  const knownPaths = sortedPaths(new Set(entries.map((e) => e.path)));
  const out: ArtifactFileReference[] = [];
  messages.forEach((message, messageIndex) => {
    let nodeIndex = 0;
    const text = message.text ?? "";
    const hasStructuredCommand =
      message.kind === "commandExecution" && message.commandExecution !== undefined;
    if (text !== "" && !hasStructuredCommand) {
      const bodyLinks =
        message.role === "user" || message.role === "assistant"
          ? markdownDocumentLinks(text, new Set(knownPaths), projectPath)
          : linkifySegments(text, knownPaths)
              .filter((segment) => segment.type === "file")
              .map((segment) => ({ path: segment.value, fragment: null }));
      for (const link of bodyLinks) {
        // 只定位可识别的文件身份：已知条目用其身份键；未列出的链接保留路径
        // （不按 basename 猜同名文件，也不冒充文件表里的另一份）。
        const matched = entries.find((entry) => entry.path === link.path);
        if (matched === undefined && !includeUnlisted) continue;
        out.push({
          messageId: message.id,
          messageIndex,
          nodeIndex,
          via: "body",
          artifactId: null,
          path: link.path,
          fileKey: matched?.fileKey ?? null,
          fragment: link.fragment,
        });
        nodeIndex += 1;
      }
    }
    for (const artifact of message.artifacts ?? []) {
      if (!isLocalArtifact(artifact)) continue;
      out.push({
        messageId: message.id,
        messageIndex,
        nodeIndex,
        via: "artifact",
        artifactId: artifact.artifactId,
        path: artifact.path,
        fileKey: artifact.fileKey,
        fragment: null,
      });
      nodeIndex += 1;
    }
  });
  return out;
}

/** 引用是否命中目标身份：给了 messageId 就只认那条消息（C13 精确反查）；双方都有
 *  fileKey 时以键为准，否则退化为 path 全等。
 *
 * `narrowNode`（C13）：只在 messageId 已把范围限定到**单条消息**时启用。启用时
 * 片段与附件节点身份参与匹配——同一条消息里同一文件的两个片段是两个节点，点击
 * 较早一处后反查必须回到那一处，而不是「同消息的最后一个同路径节点」。 */
function referenceMatches(
  reference: ArtifactFileReference,
  target: ArtifactJumpTarget,
  narrowNode: boolean
): boolean {
  if (target.messageId !== undefined && target.messageId !== null) {
    if (reference.messageId !== target.messageId) return false;
  }
  if (narrowNode) {
    const fragment = target.fragment ?? "";
    if (fragment !== "" && reference.fragment !== fragment) return false;
    const artifactId = target.nodeIdentity?.artifactId ?? "";
    if (artifactId !== "" && reference.artifactId !== artifactId) return false;
    // 正文节点身份：片段缺省（链接本身没有锚点）时用节点序号消歧——只对正文节点
    // 生效（附件节点用自己的 artifactId）。序号来自同一消息源，漂移时精确匹配落空、
    // 由上层退化为同消息同文件的最后引用（不跨消息）。
    if (
      target.nodeIdentity?.kind === "body" &&
      target.nodeIdentity.nodeIndex !== undefined &&
      reference.via === "body" &&
      reference.nodeIndex !== target.nodeIdentity.nodeIndex
    ) {
      return false;
    }
    // 点击侧记录的是正文节点时，精确匹配只认正文节点；同一文件的附件节点由
    // 退化轮（不启用窄化）兜底，不在这里冒充「点中的那一处」。
    if (target.nodeIdentity?.kind === "body" && reference.via !== "body") return false;
  }
  if (target.fileKey !== null && reference.fileKey !== null) {
    return target.fileKey === reference.fileKey;
  }
  return target.path !== "" && reference.path !== null && reference.path === target.path;
}

/** 是否有「节点级」窄化条件（片段 / 附件节点 id / 正文节点序号）。 */
function hasNodeNarrowing(target: ArtifactJumpTarget): boolean {
  return (
    (target.fragment ?? "") !== "" ||
    (target.nodeIdentity?.artifactId ?? "") !== "" ||
    (target.nodeIdentity?.kind === "body" && target.nodeIdentity.nodeIndex !== undefined)
  );
}

/** 在给定引用表里从新到旧找第一个命中（可选启用节点窄化）。 */
function lastMatchingReference(
  references: readonly ArtifactFileReference[],
  target: ArtifactJumpTarget,
  narrowNode: boolean
): FileReferenceHit | null {
  for (let i = references.length - 1; i >= 0; i -= 1) {
    const reference = references[i];
    if (!referenceMatches(reference, target, narrowNode)) continue;
    return {
      messageId: reference.messageId,
      via: reference.via,
      artifactId: reference.artifactId,
      path: reference.path,
      nodeIndex: reference.nodeIndex,
      fragment: reference.fragment,
    };
  }
  return null;
}

/**
 * 在**一页**消息里找目标文件的最近一次引用（从新到旧）。
 *
 * 返回 null 表示这一页没有可识别引用；调用方据此决定是否继续读取更早页——不是
 * “该文件从未被引用”的结论（见 `useArtifactJump` 的有界状态机）。
 *
 * C13：`target.messageId` 给出时只在这条消息内匹配——「打开未列入文件表的文档后
 * 反查」必须回到点击的那条消息，而不是最近一次同路径引用。正文里尚未列入
 * `/session-files` 的文档链接同样参与匹配（否则能打开的文件永远搜不到）。
 *
 * C13（片段）：`target.messageId` + `target.fragment` 同时给出时，先找该片段的
 * 精确节点；该消息内确实没有这个片段（旧载荷/链接写法漂移）才退化为同消息同
 * 文件的最后一个引用。退化只在单条消息内发生，绝不跨消息「找一个差不多的」。
 */
export function findLastFileReference(
  page: readonly ProjectedMessage[],
  target: ArtifactJumpTarget,
  entries: readonly SessionFileEntry[],
  projectPath?: string
): FileReferenceHit | null {
  const references = collectReferences(page, entries, projectPath, true);
  const scopedToMessage =
    target.messageId !== undefined && target.messageId !== null && target.messageId !== "";
  const exact = lastMatchingReference(
    references,
    target,
    scopedToMessage && hasNodeNarrowing(target)
  );
  if (exact !== null || !scopedToMessage || !hasNodeNarrowing(target)) return exact;
  return lastMatchingReference(references, target, false);
}

/** 按引用找到既有条目下标：键优先、缺失键退化为路径；键不同不猜同文件。 */
function findEntryIndex(
  entries: readonly SessionFileEntry[],
  reference: ArtifactFileReference
): number | null {
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i];
    if (reference.fileKey !== null && entry.fileKey !== undefined && entry.fileKey !== "") {
      if (entry.fileKey === reference.fileKey) return i;
      continue;
    }
    if (reference.path !== null && entry.path === reference.path) return i;
  }
  return null;
}

interface ReferenceGroup {
  entryIndex: number | null;
  /** 该组出现过的显式 fileKey（同 path 但两侧键不同 = 不同身份，不猜测合并）。 */
  keys: Set<string>;
  /** 范围内最近一条引用（任意节点类型；用于排序与“来源定位指向最近引用”）。 */
  newest: ArtifactFileReference;
  /** 最近一条结构化引用（用于来源/状态标签）。 */
  newestArtifact: ArtifactFileReference | null;
  /** 最近一条可打开的附件引用（用于缺失条目建行）。 */
  newestOpenable: { node: ArtifactNode; reference: ArtifactFileReference } | null;
  /** 引用中可打开附件的最强来源池（写来源不被弱来源撤销）。 */
  strongestOrigin: NonNullable<SessionFileEntry["origin"]>;
  /** 本组是否出现过「修改已完成」的证据（决定 `modified` 与写池提升）。 */
  writeCompleted: boolean;
  /** 该组已知的第一个非空 fileKey（旧载荷无键的后续引用不能抹掉已知身份键）。 */
  knownKey: string | null;
  count: number;
}

/** 收集页内附件节点（artifactId → 可打开性/来源）；正文与池建行共用。 */
function artifactNodes(messages: readonly ProjectedMessage[]): Map<string, ArtifactNode> {
  const out = new Map<string, ArtifactNode>();
  for (const message of messages) {
    for (const artifact of message.artifacts ?? []) {
      out.set(artifact.artifactId, {
        artifact,
        openable: artifactOpenPath(artifact) !== null,
      });
    }
  }
  return out;
}

/**
 * 合并后端文件条目与结构化引用，得到文件面板视图（顺序已按本任务规则排好）。
 *
 * @param entries 后端 `/session-files` 条目（已按 `lastSeq` 降序）。
 * @param messages 本次参考范围（canonical 旧→新，最多五页：尾窗 + 至多四页缓存）。
 */
export function buildArtifactFileView(
  entries: readonly SessionFileEntry[],
  messages: readonly ProjectedMessage[],
  projectPath?: string
): ArtifactFileEntry[] {
  const references = collectReferences(messages, entries, projectPath);
  const nodes = artifactNodes(messages);
  // 摘要规则与卡片同源：同回合、附件之前最近一条非空用户消息；不借上一回合。
  const contexts = buildArtifactMessageContexts(messages);
  const groups = new Map<string, ReferenceGroup>();
  /** 已出现身份索引：同一 fileKey / 同一 path 的后续引用并入同一组（不猜别名）。 */
  const byKey = new Map<string, string>();
  const byPath = new Map<string, string>();

  for (const reference of references) {
    const entryIndex = findEntryIndex(entries, reference);
    let identity: string | null = null;
    if (entryIndex !== null) {
      identity = `entry:${entryIndex}`;
    } else if (reference.fileKey !== null && byKey.has(reference.fileKey)) {
      identity = byKey.get(reference.fileKey) as string;
    } else if (reference.path !== null && byPath.has(reference.path)) {
      const candidate = byPath.get(reference.path) as string;
      const candidateGroup = groups.get(candidate);
      // 两侧都有显式 fileKey 且不同：同一展示路径也不猜测为同一身份
      const conflictsWithKey =
        reference.fileKey !== null &&
        candidateGroup !== undefined &&
        candidateGroup.keys.size > 0 &&
        !candidateGroup.keys.has(reference.fileKey);
      if (!conflictsWithKey) identity = candidate;
    }
    if (identity === null) {
      identity = reference.fileKey !== null ? `key:${reference.fileKey}` : `path:${reference.path}`;
    }
    if (reference.fileKey !== null && !byKey.has(reference.fileKey)) {
      byKey.set(reference.fileKey, identity);
    }
    if (reference.path !== null && !byPath.has(reference.path)) {
      byPath.set(reference.path, identity);
    }

    const node = reference.artifactId !== null ? nodes.get(reference.artifactId) : undefined;
    let group = groups.get(identity);
    if (group === undefined) {
      group = {
        entryIndex,
        keys: new Set<string>(),
        newest: reference,
        newestArtifact: null,
        newestOpenable: null,
        strongestOrigin: "session_artifact",
        writeCompleted: false,
        knownKey: reference.fileKey,
        count: 0,
      };
      groups.set(identity, group);
    }
    if (reference.fileKey !== null) {
      group.keys.add(reference.fileKey);
      if (group.knownKey === null) group.knownKey = reference.fileKey;
    }
    group.count += 1;
    group.newest = reference; // references 已按时间顺序：后写即更新
    if (reference.via === "artifact" && node !== undefined) {
      group.newestArtifact = reference;
      const origin = originOf(node.artifact);
      if (ORIGIN_RANK[origin] > ORIGIN_RANK[group.strongestOrigin]) {
        group.strongestOrigin = origin;
      }
      if (changeCompleted(node.artifact)) group.writeCompleted = true;
      if (node.openable) group.newestOpenable = { node, reference };
    }
  }

  const view: ArtifactFileEntry[] = entries.map((entry) => ({
    ...entry,
    artifactSource: null,
    sourceStatus: null,
    changeKind: null,
    summary: null,
    lastReference: null,
  }));

  for (const group of groups.values()) {
    const source = group.newestArtifact;
    if (group.entryIndex !== null) {
      // 既有条目：来源池/已修改标志一律沿用后端，附件只补行为标签与最近引用
      const target = view[group.entryIndex];
      target.artifactSource = artifactSourceOf(nodes, source);
      target.sourceStatus = artifactField(nodes, source, "sourceStatus");
      target.changeKind = artifactField(nodes, source, "changeKind");
      target.summary = artifactSummaryOf(nodes, source, contexts);
      target.lastReference = group.newest;
      continue;
    }
    const seed = group.newestOpenable;
    if (seed === null || seed.reference.path === null) continue; // 无路径无法成为本地池条目
    view.push({
      path: seed.reference.path,
      // 旧载荷的新引用可能没有键：优先用本组已知键，别把已知身份降级成 path-only
      fileKey: group.knownKey ?? seed.reference.fileKey ?? undefined,
      // 没有 rollout seq 证据：中性占位 0（不把 IPC 顺序写成 lastSeq、不用负数）
      lastSeq: 0,
      lastTs: null,
      hits: group.count,
      // `origin` 是 spec §4.4 的来源类别映射，不是成功声明；写来源与 `modified`
      // 只在**有完成证据**时提升（批准计划任务 7）。fileChange 的状态枚举未实测，
      // 因此修改类引用当前一律落在中性来源、`modified=false`——既满足
      // `modified == (origin == ToolWrite)`，又不凭来源名称虚构成功写盘。
      // 状态/变更类型仍按原始标量展示。仅**新建**行如此；既有条目一律不提升、
      // 不撤销（见上方分支）。
      modified: group.writeCompleted,
      origin: group.strongestOrigin,
      artifactSource: artifactSourceOf(nodes, source),
      sourceStatus: artifactField(nodes, source, "sourceStatus"),
      changeKind: artifactField(nodes, source, "changeKind"),
      summary: artifactSummaryOf(nodes, source, contexts),
      lastReference: group.newest,
    });
  }

  // 排序：有引用证据的按最近引用倒序（同日按节点序号）；其余保持后端相对顺序
  return view
    .map((entry, index) => ({ entry, index }))
    .sort((a, b) => {
      const left = a.entry.lastReference;
      const right = b.entry.lastReference;
      if (left !== null && right !== null) {
        if (left.messageIndex !== right.messageIndex) {
          return right.messageIndex - left.messageIndex;
        }
        if (left.nodeIndex !== right.nodeIndex) return right.nodeIndex - left.nodeIndex;
        return a.index - b.index;
      }
      if (left !== null) return -1;
      if (right !== null) return 1;
      return a.index - b.index;
    })
    .map((item) => item.entry);
}

/** 附件节点的来源（正文引用没有来源 → null）。 */
function artifactSourceOf(
  nodes: Map<string, ArtifactNode>,
  reference: ArtifactFileReference | null
): ArtifactSource | null {
  if (reference === null || reference.artifactId === null) return null;
  return nodes.get(reference.artifactId)?.artifact.source ?? null;
}

/** 附件节点的原始标量字段（不翻译、不映射成功/失败语义）。 */
function artifactField(
  nodes: Map<string, ArtifactNode>,
  reference: ArtifactFileReference | null,
  field: "sourceStatus" | "changeKind"
): string | null {
  if (reference === null || reference.artifactId === null) return null;
  return nodes.get(reference.artifactId)?.artifact[field] ?? null;
}

/** 来源摘要：与卡片同规则（同回合、附件前最近非空用户消息 → 附件摘要 → null），
 *  统一 24 字封顶。无结构化附件引用（纯正文/后端行）→ null，不猜来源。 */
function artifactSummaryOf(
  nodes: Map<string, ArtifactNode>,
  reference: ArtifactFileReference | null,
  contexts: Map<string, ArtifactMessageContext>
): string | null {
  if (reference === null || reference.artifactId === null) return null;
  const artifact = nodes.get(reference.artifactId)?.artifact;
  if (artifact === undefined) return null;
  return (
    capArtifactSummary(contexts.get(reference.messageId)?.turnPrompt) ??
    capArtifactSummary(artifact.summary)
  );
}
