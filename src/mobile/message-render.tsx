// 会话消息渲染器（2026-10-09 观察台 T6 从 SessionDetail 纯搬家）：会话详情与
// 子 agent 详情共用同一套视觉与交互（spec §三.5「不另造一套」）。纯搬家零语义
// 变化——renderBody 的 per-kind 分支（markdown/plan 卡/工具参数升格）注释随代码
// 一并迁来，原样保留。
import {
  Children,
  createContext,
  isValidElement,
  useCallback,
  useContext,
  useId,
  useMemo,
  type ReactNode,
} from "react";
import ReactMarkdown, { defaultUrlTransform, type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import rehypeHighlight from "rehype-highlight";
import { unified } from "unified";
import i18n from "@/i18n";
import { CopyableTextBlock, CopyButton, reactTextContent } from "./CopyableTextBlock";
import type { ArtifactAddress, ArtifactNodeIdentity } from "./artifact-links";
import type { SessionMessage, SessionFileEntry } from "./api";

/** 已知路径按长度降序（最长优先替换：路径互为前缀时不被短路径截断）。
 *  2026-10-09 T6 随渲染器从 SessionDetail 迁入（评审 P3-10：原处删除防死代码；
 *  勿在 hook 内再内联第二份排序） */
export function sortedPaths(files: Set<string>): string[] {
  return [...files].sort((a, b) => b.length - a.length);
}

/** 链接化分段元素：文本段或命中已知路径的文件段 */
type LinkSegment = { type: "text" | "file"; value: string };

interface MarkdownNode {
  type: string;
  value?: string;
  url?: string;
  title?: string | null;
  children?: MarkdownNode[];
  [key: string]: unknown;
}

/** 纯文本分段链接化：按已知路径把正文切成文本段与文件段（thinking / tool-result 用） */
export function linkifySegments(text: string, files: string[], wholePath = false): LinkSegment[] {
  if (!wholePath) return linkifyUnquoted(text, files, false);
  // 逐窗引号里的空格属于原路径。整段不在清单时保留原文，不再找内部的较短文件名。
  const result: LinkSegment[] = [];
  let cursor = 0;
  const pairs: Record<string, string> = {
    '"': '"',
    "'": "'",
    "“": "”",
    "‘": "’",
    "「": "」",
    "『": "』",
  };
  // 每行按引号类型收集定界符。先确定完整序列，闭引号不再兼作下一对的起点。
  const marks = new Map<string, number[]>();
  const ends = new Map<number, number>();
  const ambiguous = new Set<number>();
  const afterWord = (at: number) => /[a-z0-9]/i.test(text[at - 1] ?? "");
  const possessive = (at: number) => afterWord(at) && /\s/.test(text[at + 1] ?? "");
  // 配对与保护区间共享同一登记点。相同起点的短片段不能截断已有路径。
  function addRange(start: number, end: number, exact = false) {
    if (start > end) return;
    const previous = ends.get(start);
    if (!exact || previous !== undefined) ambiguous.add(start);
    ends.set(start, Math.max(previous ?? end, end));
  }
  function pairLine(lineEnd: number) {
    const partials: number[] = [];
    for (const [close, positions] of marks) {
      if (close === '"' || close === "'") {
        if (positions.length % 2) partials.push(positions[positions.length - 1]);
        // 直单引号多出一枚时，优先将词尾所有格保留在原名中。
        if (close === "'" && positions.length % 2) {
          // 从左到右保留候选。下一枚若在词尾就不能开新对，或已能核实含撇号的全名。
          let extra = -1;
          for (let i = 1; i < positions.length; i += 2) {
            if (!possessive(positions[i])) continue;
            extra = i;
            const next = positions[i + 1];
            if (afterWord(next) || files.includes(text.slice(positions[i - 1] + 1, next))) break;
          }
          if (extra !== -1) positions.splice(extra, 1);
        }
        // 奇数序列的空隙不作裸匹配。若仅有一对相邻标记精确命中，单独保留这对。
        if (positions.length % 2) {
          if (positions.length > 1) {
            const last = positions[positions.length - 1];
            let exact = -1;
            for (let i = 1; i < positions.length; i++) {
              if (!files.includes(text.slice(positions[i - 1] + 1, positions[i]))) continue;
              if (exact !== -1) {
                exact = -1;
                break;
              }
              exact = i;
            }
            if (exact === -1) addRange(positions[0], last);
            else {
              const start = positions[exact - 1];
              const end = positions[exact];
              addRange(positions[0], start - 1);
              addRange(start, end, true);
              addRange(end + 1, last);
            }
          }
        } else {
          for (let i = 0; i < positions.length; i += 2)
            addRange(positions[i], positions[i + 1], true);
        }
        continue;
      }
      let open: number | undefined;
      for (let i = 0; i < positions.length; i++) {
        const at = positions[i];
        if (text[at] !== close) {
          if (open !== undefined) addRange(open, at - 1);
          open = at;
        } else if (open !== undefined) {
          if (close === "’" && possessive(at) && text[positions[i + 1]] === close) continue;
          addRange(open, at, true);
          open = undefined;
        }
      }
      if (open !== undefined) partials.push(open);
    }
    // 流式消息尚未闭合时，只保护到下一组独立引用或行尾，不把目录末段当成裸文件。
    for (const start of partials) {
      let end = start + 1;
      while (end < lineEnd && !ends.has(end)) end++;
      if (!/[/\\]/.test(text.slice(start + 1, end))) continue;
      addRange(start, end - 1);
    }
    marks.clear();
  }
  for (const match of text.matchAll(/["'“”‘’「」『』\r\n]/gu)) {
    const at = match.index!;
    const ch = match[0];
    if (ch === "\r" || ch === "\n") {
      pairLine(at);
      continue;
    }
    const close = pairs[ch] ?? ch;
    const positions = marks.get(close) ?? [];
    // 单词内撇号和首对之前的英语所有格不参与配对。
    if (
      (ch === "'" || ch === "’") &&
      afterWord(at) &&
      (/[a-z0-9]/i.test(text[at + 1] ?? "") || positions.length === 0)
    )
      continue;
    positions.push(at);
    marks.set(close, positions);
  }
  pairLine(text.length);
  for (let start = 0; start < text.length; start++) {
    let at = ends.get(start);
    if (at === undefined) continue;
    // 不同引号可能交错。沿起点扫描完整并集，仅无冲突的单个引用可精确匹配。
    let conflict = ambiguous.has(start);
    for (let inner = start + 1; inner <= at; inner++) {
      const end = ends.get(inner);
      if (end !== undefined) {
        conflict = true;
        at = Math.max(at, end);
      }
    }
    const ch = text[at];
    if (start > cursor) result.push(...linkifyUnquoted(text.slice(cursor, start), files, true));
    const path = text.slice(start + 1, at);
    const adjacent =
      /[a-zA-Z0-9_./\\-]/.test(text[start - 1] ?? "") ||
      /[a-zA-Z0-9_/\\-]/.test(text[at + 1] ?? "") ||
      (text[at + 1] === "." && /\S/.test(text[at + 2] ?? ""));
    if (!conflict && pairs[text[start]] === ch && !adjacent && path && files.includes(path)) {
      result.push(
        { type: "text", value: text[start] },
        { type: "file", value: path },
        { type: "text", value: ch }
      );
    } else result.push({ type: "text", value: text.slice(start, at + 1) });
    cursor = at + 1;
    start = at;
  }
  if (cursor < text.length) result.push(...linkifyUnquoted(text.slice(cursor), files, true));
  return result;
}

function linkifyUnquoted(text: string, files: string[], wholePath: boolean): LinkSegment[] {
  let segments: LinkSegment[] = [{ type: "text", value: text }];
  for (const p of files) {
    if (!p) continue;
    const next: LinkSegment[] = [];
    for (const seg of segments) {
      if (seg.type !== "text" || !seg.value.includes(p)) {
        next.push(seg);
        continue;
      }
      if (wholePath) {
        // 只在完整词边界接入逐窗链接，避免把另一个目录或更长文件名的子串变成按钮。
        const boundary = (ch: string | undefined) =>
          ch === undefined || /[\s"'‘’“”()（）[\]【】<>《》,，。;；、！？]/u.test(ch);
        let start = 0;
        for (let at = seg.value.indexOf(p); at !== -1; at = seg.value.indexOf(p, at + p.length)) {
          if (!boundary(seg.value[at - 1]) || !boundary(seg.value[at + p.length])) continue;
          if (start < at) next.push({ type: "text", value: seg.value.slice(start, at) });
          next.push({ type: "file", value: p });
          start = at + p.length;
        }
        if (start < seg.value.length) next.push({ type: "text", value: seg.value.slice(start) });
        continue;
      }
      const parts = seg.value.split(p);
      parts.forEach((part, i) => {
        if (part) next.push({ type: "text", value: part });
        if (i < parts.length - 1) next.push({ type: "file", value: p });
      });
    }
    segments = next;
  }
  return segments;
}

/** ReactMarkdown 所用的 CommonMark parser；代码位置与可渲染文本同源。 */
const markdownParser = unified().use(remarkParse).use(remarkGfm);

/** CommonMark 会把 UNC 首个反斜杠当成转义；仅从该链接的源文本恢复明确的 UNC 写法。 */
function sourceUncHref(node: MarkdownNode, source: string): string | null {
  const position = node.position as
    { start?: { offset?: number }; end?: { offset?: number } } | undefined;
  const start = position?.start?.offset;
  const end = position?.end?.offset;
  if (typeof start !== "number" || typeof end !== "number") return null;
  const raw = source.slice(start, end);
  const lastChild = node.children?.[node.children.length - 1];
  const childPosition = lastChild?.position as { end?: { offset?: number } } | undefined;
  const childEnd = childPosition?.end?.offset;
  const targetSource =
    node.type === "definition"
      ? raw
      : typeof childEnd === "number"
        ? source.slice(childEnd, end)
        : raw;
  const explicitUnc =
    node.type === "definition"
      ? /^\[[^\]\r\n]+\]:\s*<\\\\[^>\r\n]*>/.test(targetSource)
      : /^(?:\]\(|\[\]\()\s*<\\\\[^>\r\n]*>/.test(targetSource);
  if (!explicitUnc || typeof node.url !== "string" || !node.url.startsWith("\\")) {
    return null;
  }
  // 其余字符和实体由 CommonMark 解析；源文本只证明被转义掉的 UNC 前缀。
  return node.url.startsWith("\\\\") ? node.url : `\\${node.url}`;
}

/** Markdown 正文中可链接的路径段；code / inlineCode / 既有链接节点不参与。 */
export function linkifyMarkdownSegments(text: string, files: string[]): LinkSegment[] {
  const tree = markdownParser.parse(text) as unknown as MarkdownNode;
  const segments: LinkSegment[] = [];
  const visit = (node: MarkdownNode) => {
    if (
      node.type === "code" ||
      node.type === "inlineCode" ||
      node.type === "link" ||
      node.type === "linkReference"
    )
      return;
    if (node.type === "text" && typeof node.value === "string") {
      segments.push(...linkifySegments(node.value, files));
      return;
    }
    node.children?.forEach(visit);
  };
  visit(tree);
  return segments;
}

/** 规范化 remark 树上的 `data-tuvis-node-index`（hast 为 camelCase；两种形态都认）。 */
function nodeIndexOf(node: { properties?: Record<string, unknown> } | undefined): number | null {
  const raw = node?.properties?.dataTuvisNodeIndex ?? node?.properties?.["data-tuvis-node-index"];
  const value = typeof raw === "string" ? Number(raw) : raw;
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

/** 正文引用节点身份（T09 `ArtifactNodeIdentity`）：至少 `{kind:"body"}`；能稳定
 *  计数时带 nodeIndex。索引口径与 `artifact-links.collectReferences` 相同（文档
 *  顺序：正文链接在前、附件节点在后），用于同消息同文件多处引用时选中点中那一处。 */
function bodyNodeIdentity(nodeIndex: number | null): ArtifactNodeIdentity {
  const identity: ArtifactNodeIdentity = { kind: "body" };
  if (nodeIndex !== null) identity.nodeIndex = nodeIndex;
  return identity;
}

/** remark 插件：把可见 Markdown 文本节点中的已知路径改成文件链接，并给每个
 *  正文引用节点标上与反查一致的 `data-tuvis-node-index`（T09/T13 共享）。
 *
 *  计数口径（与 `artifact-links` 的 `markdownDocumentLinks` 文档顺序一致）：
 *  每个可解析为本地目标的 link/linkReference、每个文本路径段各占一个序号；
 *  脚注定义内的链接不计数（保守省略 → 反查退化为同消息同文件，不猜节点）。
 *  `projectPath` 与渲染期解析必须同一基准，否则相对链接的本地判定会漂移。 */
export function remarkFileLinks(files: string[], projectPath?: string, wholePath = false) {
  return () => (tree: MarkdownNode, file: { value: unknown }) => {
    const source = typeof file.value === "string" ? file.value : "";
    /** UNC 改写用（原行为）：只存明确的 UNC 源文本，普通链接保持 `<a>`。 */
    const definitions = new Map<string, string | null>();
    /** 计数用：definition 的完整目标（UNC 恢复串或普通 URL），判定本地引用。 */
    const referenceHrefs = new Map<string, string>();
    const collect = (node: MarkdownNode) => {
      if (node.type === "definition" && typeof node.identifier === "string") {
        const id = node.identifier.toLowerCase();
        if (!definitions.has(id)) definitions.set(id, sourceUncHref(node, source));
        if (typeof node.url === "string" && !referenceHrefs.has(id)) {
          referenceHrefs.set(id, sourceUncHref(node, source) ?? node.url);
        }
      }
      node.children?.forEach(collect);
    };
    collect(tree);
    const fileSet = new Set(files);
    let bodyIndex = 0;
    const attachIndex = (node: MarkdownNode, index: number | null) => {
      if (index === null) return;
      const data = (node.data ?? {}) as { hProperties?: Record<string, unknown> };
      node.data = {
        ...data,
        hProperties: { ...data.hProperties, "data-tuvis-node-index": index },
      };
    };
    const localHrefOf = (node: MarkdownNode): string | null => {
      if (node.type === "link") {
        return sourceUncHref(node, source) ?? (typeof node.url === "string" ? node.url : null);
      }
      const id = typeof node.identifier === "string" ? node.identifier.toLowerCase() : "";
      return referenceHrefs.get(id) ?? null;
    };
    const transform = (node: MarkdownNode, counted = true): MarkdownNode[] => {
      // 脚注定义在 GFM 里统一排到文末；T09 的收集器也在正文之后处理它们。
      // 为了不让「文内位置 vs 文末位置」改变前面的序号，这里整段保守省略计数。
      if (node.type === "footnoteDefinition") {
        if (node.children !== undefined) {
          node.children = node.children.flatMap((child) => transform(child, false));
        }
        return [node];
      }
      if (node.type === "link" || node.type === "linkReference") {
        const href = localHrefOf(node);
        const isLocal = href !== null && resolveDocHref(href, projectPath, fileSet) !== null;
        const index = isLocal && counted ? bodyIndex++ : null;
        const raw =
          node.type === "link"
            ? sourceUncHref(node, source)
            : typeof node.identifier === "string"
              ? (definitions.get(node.identifier.toLowerCase()) ?? null)
              : null;
        const path = raw === null ? null : resolveDocHref(raw, undefined, fileSet);
        if (path !== null) {
          node.type = "link";
          node.url = `#file:${encodeURIComponent(path)}`;
          node.data = {
            hProperties: {
              "data-tuvis-file-path": path,
              "data-tuvis-fragment": raw?.split("#")[1],
            },
          };
        }
        attachIndex(node, index);
        const references: MarkdownNode[] = [];
        const stripFootnotes = (child: MarkdownNode): MarkdownNode | null => {
          if (child.type === "footnoteReference") {
            references.push(child);
            return null;
          }
          if (child.children === undefined) return child;
          const children = child.children
            .map(stripFootnotes)
            .filter((item): item is MarkdownNode => item !== null);
          return children.length === 0 ? null : { ...child, children };
        };
        if (node.children !== undefined) {
          const children = node.children
            .map(stripFootnotes)
            .filter((item): item is MarkdownNode => item !== null);
          if (references.length > 0) {
            if (children.length === 0) {
              const data = (node.data ?? {}) as { hProperties?: Record<string, unknown> };
              node.data = {
                ...data,
                hProperties: {
                  ...data.hProperties,
                  "aria-label": node.url ?? node.identifier ?? "link",
                },
              };
            }
            return [{ ...node, children }, ...references];
          }
        }
      }
      if (
        node.type === "code" ||
        node.type === "inlineCode" ||
        node.type === "link" ||
        node.type === "linkReference"
      )
        return [node];
      if (node.type === "text" && typeof node.value === "string") {
        return linkifySegments(node.value, files, wholePath).map((segment): MarkdownNode => {
          if (segment.type !== "file") return { type: "text", value: segment.value };
          const index = counted ? bodyIndex++ : null;
          return {
            type: "link",
            url: `#file:${encodeURIComponent(segment.value)}`,
            title: null,
            data: {
              hProperties: {
                "data-tuvis-file-path": segment.value,
                ...(index !== null ? { "data-tuvis-node-index": index } : {}),
              },
            },
            children: [{ type: "text", value: segment.value }],
          };
        });
      }
      if (node.children !== undefined) {
        node.children = node.children.flatMap((child) => transform(child, counted));
      }
      return [node];
    };
    if (tree.children !== undefined) {
      tree.children = tree.children.flatMap((child) => transform(child));
    }
  };
}

/** 计划正文抽取（2026-09-20 用户实测：ExitPlanMode 的整篇计划在手机上是 \n 字面量汤）。
 *  后端把工具输入原封透传为 JSON 串（claude content.rs:413 / zcode content.rs:1630
 *  同为 serde_json::to_string），字符串值里的换行全是 `\n` 转义，塞进 <pre> 不可读。
 *  按形态识别：toolArgs 解析出**非空字符串 `plan` 字段** → 返回该正文（走 markdown
 *  渲染）；其余一切情况 → null（维持原样渲染）。不看 toolName——zcode 的
 *  ExitPlanMode 输入同为 {plan}（zcode.cjs：校验 e.plan.trim()），但 兔维斯 记录的
 *  是显示 title，按名字匹配会漏；形态匹配 claude/zcode 同覆盖。
 *  注意：纯 pretty-print（stringify(_,null,2)）救不了——字符串值里的 \n 依然是
 *  转义（JSON 规范）。用户裁决：其他工具的参数渲染不做通用美化。
 *  2026-10-09 T6 随 renderBody 迁入本文件并 export（评审 P1-3：renderBody 的
 *  tool-call 分支消费它——留在 SessionDetail 会循环 import；仓内无其他消费方，
 *  已核实。isPlanPending 仍留守 SessionDetail——详情页挂载门专属，renderBody
 *  不消费）。 */
export function extractPlanBody(toolArgs: string): string | null {
  try {
    const parsed = JSON.parse(toolArgs) as { plan?: unknown };
    if (typeof parsed?.plan === "string" && parsed.plan.trim() !== "") {
      return parsed.plan;
    }
    return null;
  } catch {
    return null;
  }
}

/** 工具参数详情格式化上限（C14）：超过即按原文降级，不做潜在爆内存的美化。 */
export const TOOL_ARGS_PRETTY_MAX_CHARS = 20_000;

export interface ToolArgsView {
  /** json = 已按两空格缩进；text = 原文降级（非法/非对象/超长/截断）。 */
  format: "json" | "text";
  /** 授权可显示的原串——「复制原文」逐字复制它，不复制格式化结果。 */
  original: string;
  /** 实际展示文本（json 为缩进版；text 为原串）。 */
  display: string;
}

/** 已有 `toolArgs` 的呈现投影：合法且尺寸合适的 JSON 两空格缩进；
 *  普通文本、非法/超长 JSON 原样降级（不猜、不吞内容）。 */
export function formatToolArgs(toolArgs: string): ToolArgsView {
  if (toolArgs.length > TOOL_ARGS_PRETTY_MAX_CHARS) {
    return { format: "text", original: toolArgs, display: toolArgs };
  }
  const fallback: ToolArgsView = { format: "text", original: toolArgs, display: toolArgs };
  try {
    const parsed = JSON.parse(toolArgs) as unknown;
    if (parsed === null || typeof parsed !== "object") return fallback;
  } catch {
    return fallback;
  }
  // 只调整字符串外的空白，保留数字字面量、重复键与转义；限制输出增长。
  let display = "";
  let depth = 0;
  let inString = false;
  let escaped = false;
  let previousSignificant = "";
  const append = (part: string) => {
    display += part;
    return display.length <= TOOL_ARGS_PRETTY_MAX_CHARS;
  };
  for (let index = 0; index < toolArgs.length; index += 1) {
    const char = toolArgs[index];
    if (inString) {
      if (!append(char)) return fallback;
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === '"') {
        inString = false;
        previousSignificant = char;
      }
      continue;
    }
    if (/\s/.test(char)) continue;
    if (char === '"') {
      inString = true;
      if (!append(char)) return fallback;
    } else if (char === "{" || char === "[") {
      depth += 1;
      if (depth > 100 || !append(char)) return fallback;
      const next = toolArgs.slice(index + 1).match(/^\s*(.)/)?.[1];
      if (next !== "}" && next !== "]" && !append(`\n${"  ".repeat(depth)}`)) return fallback;
    } else if (char === "}" || char === "]") {
      depth -= 1;
      if (
        previousSignificant !== "{" &&
        previousSignificant !== "[" &&
        !append(`\n${"  ".repeat(depth)}`)
      )
        return fallback;
      if (!append(char)) return fallback;
    } else if (char === ",") {
      if (!append(`,\n${"  ".repeat(depth)}`)) return fallback;
    } else if (char === ":") {
      if (!append(": ")) return fallback;
    } else if (!append(char)) return fallback;
    previousSignificant = char;
  }
  return { format: "json", original: toolArgs, display };
}

/** 折叠 `.`/`..` 段（仅用于相对文档链接的候选路径）。 */
function normalizeRelativePath(path: string): string {
  const prefix = path.startsWith("//") ? "//" : path.startsWith("/") ? "/" : "";
  const parts: string[] = [];
  for (const part of path.split("/")) {
    if (part === "" || part === ".") continue;
    if (part === "..") {
      const rootParts = prefix === "//" ? 2 : 0;
      if (parts.length > rootParts && parts[parts.length - 1] !== "..") parts.pop();
      else if (prefix === "") parts.push("..");
      continue;
    }
    parts.push(part);
  }
  return `${prefix}${parts.join("/")}`;
}

/**
 * **C13**：正文文档链接的本地目标解析（渲染期纯计算，零读取）。
 *
 * - 返回 `null` = 外链或页内锚点（保持既有 `<a>` 行为；锚点绝不传给文件预览）；
 * - 绝对路径：命中已知文件返回其规范串；未命中仍返回该绝对路径，交给授权预览
 *   如实报错，绝不把宿主路径交给移动浏览器导航；
 * - 相对路径：以会话工作区为基准拼接并折叠 `.`/`..`；命中已知文件返回规范串，
 *   未命中也返回候选串（由 `/file` 端点按 D22 授权与存在性如实拒绝，**不猜**
 *   同名文件）。
 */
/** 在已知文件集中找同一目标；返回**原始**文件串（保留宿主原生分隔符）。
 *  C13：只做分隔符归一后的**精确匹配**，不再无条件大小写不敏感回落——大小写
 *  敏感宿主上会打开另一份文件；大小写不敏感宿主的链接大小写漂移宁可如实未命中，
 *  由用户重新选择，也不猜目标。 */
function findKnownFile(files: ReadonlySet<string>, candidate: string): string | null {
  if (files.has(candidate)) return candidate;
  // 只有盘符或 UNC 明确表明 Windows 路径时才归一分隔符。
  if (!/^(?:[a-zA-Z]:[\\/]|\\\\|\/\/)/.test(candidate)) return null;
  const normalized = candidate.replace(/\\/g, "/");
  const matches = [...files].filter((file) => file.replace(/\\/g, "/") === normalized);
  return matches.length === 1 ? matches[0] : null;
}

export function resolveDocHref(
  href: string | undefined,
  projectPath: string | undefined,
  files: ReadonlySet<string>
): string | null {
  if (!href || href.startsWith("#") || href.startsWith("?")) return null;
  // 协议相对 `//host/path` 是外链，不是本地绝对路径。
  if (href.startsWith("//")) return null;
  // 有 scheme 但不是 Windows 盘符 → 外链（http/mailto/tel/...）。
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(href) && !/^[a-zA-Z]:(?:[\\/]|%5c|%2f)/i.test(href))
    return null;
  // C13：先按 URL 语义切 fragment/query，再解码路径——文件名里的 %23/%3F
  // 不得被当成片段分隔符截断。
  const rawPath = href.split("#")[0]?.split("?")[0] ?? "";
  if (rawPath.trim() === "") return null;
  let decoded = rawPath;
  try {
    decoded = decodeURIComponent(rawPath);
  } catch {
    /* 保留原文 */
  }
  const isUnc = decoded.startsWith("\\\\");
  // 解码后才出现的双斜杠仍是协议相对 URL，不转成本地路径。
  if (!isUnc && decoded.startsWith("//")) return null;
  const isWindows = isUnc || /^[A-Za-z]:[\\/]/.test(decoded);
  if (isWindows) {
    return findKnownFile(files, decoded) ?? decoded.replace(/\\/g, "/");
  }
  if (decoded.startsWith("/")) return findKnownFile(files, decoded) ?? decoded;
  if (!projectPath) return decoded;
  const windowsBase = /^(?:[A-Za-z]:[\\/]|\\\\|\/\/)/.test(projectPath);
  const base = (windowsBase ? projectPath.replace(/\\/g, "/") : projectPath).replace(/\/+$/, "");
  const relative = windowsBase ? decoded.replace(/\\/g, "/") : decoded;
  const joined = normalizeRelativePath(`${base}/${relative}`);
  return findKnownFile(files, joined) ?? joined;
}

/** C13：Markdown 链接 URL 转换——保留 Windows 盘符路径（`C:/…` / `C:\…`），
 *  否则 ReactMarkdown 默认规则会把 `C:` 当未知协议清空，后续路径解析永远不执行；
 *  其余仍走默认安全过滤（外链协议白名单、javascript: 等一律拒绝）。 */
export function markdownUrlTransform(url: string): string {
  if (/^[a-zA-Z]:(?:[\\/]|%5c|%2f)/i.test(url)) return url;
  return defaultUrlTransform(url);
}

/** C13：正文链接里的片段（与 MarkdownAnchor 同一口径：原始 `#` 之后全部内容，
 *  不解码——编码后的 `%23` 属于文件名，不是片段分隔符）。 */
function linkFragment(href: string | undefined): string | null {
  if (href === undefined) return null;
  const index = href.indexOf("#");
  if (index < 0) return null;
  const fragment = href.slice(index + 1);
  return fragment === "" ? null : fragment;
}

/** 正文里一个可打开的本地文档目标（C13 单一地址表示的正文侧来源）。 */
export interface MarkdownDocumentLink {
  /** 解析后的宿主路径（绝对路径，或相对工作区拼接后的候选——由 `/file` 如实裁决）。 */
  path: string;
  /** 原始片段（无则 null）；不参与同目标判等。 */
  fragment: string | null;
}

/** 与正文渲染使用相同的 Markdown 解析器和目标规则收集本地文档链接。
 *
 *  与 `markdownFileReferences` 的区别只在**是否要求已在文件表里**：本函数保留
 *  「合法但尚未列入 `/session-files`」的链接候选（如刚写入、尚未被文件池收录的
 *  文档），供点击打开与反向定位共用同一份路径/片段——不按 basename 猜身份。 */
export function markdownDocumentLinks(
  text: string,
  files: ReadonlySet<string>,
  projectPath?: string
): MarkdownDocumentLink[] {
  const tree = markdownParser.parse(text) as unknown as MarkdownNode;
  const paths = sortedPaths(new Set(files));
  const definitions = new Map<string, string>();
  const footnotes = new Map<string, MarkdownNode>();
  const collectDefinitions = (node: MarkdownNode) => {
    if (
      node.type === "definition" &&
      typeof node.identifier === "string" &&
      typeof node.url === "string"
    ) {
      const identifier = node.identifier.toLowerCase();
      if (!definitions.has(identifier))
        definitions.set(identifier, sourceUncHref(node, text) ?? node.url);
    }
    if (node.type === "footnoteDefinition" && typeof node.identifier === "string") {
      const identifier = node.identifier.toLowerCase();
      if (!footnotes.has(identifier)) footnotes.set(identifier, node);
    }
    node.children?.forEach(collectDefinitions);
  };
  collectDefinitions(tree);
  const result: MarkdownDocumentLink[] = [];
  const usedFootnotes: string[] = [];
  const collectFootnoteReferences = (node: MarkdownNode) => {
    if (node.type === "footnoteReference" && typeof node.identifier === "string") {
      const identifier = node.identifier.toLowerCase();
      if (!usedFootnotes.includes(identifier)) usedFootnotes.push(identifier);
      return;
    }
    node.children?.forEach(collectFootnoteReferences);
  };
  const visit = (node: MarkdownNode) => {
    if (node.type === "footnoteReference" && typeof node.identifier === "string") {
      const identifier = node.identifier.toLowerCase();
      if (!usedFootnotes.includes(identifier)) usedFootnotes.push(identifier);
      return;
    }
    if (
      node.type === "code" ||
      node.type === "inlineCode" ||
      node.type === "definition" ||
      node.type === "footnoteDefinition"
    )
      return;
    if (node.type === "link" || node.type === "linkReference") {
      const href =
        node.type === "link"
          ? (sourceUncHref(node, text) ?? node.url)
          : typeof node.identifier === "string"
            ? definitions.get(node.identifier.toLowerCase())
            : undefined;
      const resolved = resolveDocHref(href, projectPath, files);
      if (resolved !== null) result.push({ path: resolved, fragment: linkFragment(href) });
      // 标签内的普通文字不会再次链接化，但脚注引用仍会渲染到文末。
      node.children?.forEach(collectFootnoteReferences);
      return;
    }
    if (node.type === "text" && typeof node.value === "string") {
      for (const segment of linkifySegments(node.value, paths)) {
        if (segment.type === "file") result.push({ path: segment.value, fragment: null });
      }
      return;
    }
    node.children?.forEach(visit);
  };
  visit(tree);
  // GFM 将被引用的脚注按首次引用顺序放在正文末尾，未引用定义不渲染。
  for (const identifier of usedFootnotes) footnotes.get(identifier)?.children?.forEach(visit);
  return result;
}

/** 与正文渲染使用相同的 Markdown 解析器和目标规则收集**已在文件表内**的可定位文件。 */
export function markdownFileReferences(
  text: string,
  files: ReadonlySet<string>,
  projectPath?: string
): string[] {
  return markdownDocumentLinks(text, files, projectPath)
    .filter((link) => files.has(link.path))
    .map((link) => link.path);
}

/** ReactMarkdown 的 code 元素属性：rehype-highlight 会附加 hljs / language-* 类。 */
interface CodeElementProps {
  className?: unknown;
  children?: ReactNode;
}

// 脚注引用的重复序号由转换器追加；将源标识映射到不含连字符的编号，
// 避免 `note` 的第二次引用与 `note-2` 的第一次引用生成相同 ID。
function remarkIsolateFootnoteIdentifiers() {
  return (tree: MarkdownNode) => {
    const identifiers = new Map<string, string>();
    const visit = (node: MarkdownNode) => {
      if (
        (node.type === "footnoteReference" || node.type === "footnoteDefinition") &&
        typeof node.identifier === "string"
      ) {
        const original = node.identifier;
        if (!identifiers.has(original)) identifiers.set(original, `tuvis${identifiers.size + 1}`);
        node.identifier = identifiers.get(original);
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}

/** 对齐后端 window_key。仅用当前投影的原始目录和清单明确给出的绝对键建立别名。
 * 不折叠 ..（可能跨符号链接），不裁剪有效空格，不把 POSIX 文件名里的反斜杠当目录。 */
function windowFileResolver(directory: string | undefined, entries: readonly SessionFileEntry[]) {
  if (!directory) return undefined;
  const windows = /^(?:[A-Za-z]:[\\/]|\\\\)/.test(directory);
  if (!windows && !directory.startsWith("/")) return undefined;
  const keyFor = (raw: string) => {
    if (!windows && (raw.includes("\\") || directory.includes("\\"))) return null;
    const path = windows ? raw.replace(/\\/g, "/") : raw;
    if (windows && (/^[A-Za-z]:(?!\/)/.test(path) || /^\/(?!\/)/.test(path))) return null;
    const absolute = windows ? /^(?:[A-Za-z]:\/|\/\/)/.test(path) : path.startsWith("/");
    const joined = absolute ? path : directory + "/" + path;
    const unified = windows ? joined.replace(/\\/g, "/").toLowerCase() : joined;
    const root = unified.startsWith("//") && windows ? "//" : unified.startsWith("/") ? "/" : "";
    return (
      root +
      unified
        .split("/")
        .filter((part) => part !== "" && part !== ".")
        .join("/")
    );
  };
  const aliases = new Map<string, string | null>();
  for (const entry of entries) {
    const key = keyFor(entry.path);
    if (key !== null)
      aliases.set(key, !aliases.has(key) && key === entry.fileKey ? entry.path : null);
    if (entry.fileKey && entry.fileKey !== key) aliases.set(entry.fileKey, null);
  }
  return (path: string) => {
    const key = keyFor(path);
    return key === null ? null : (aliases.get(key) ?? null);
  };
}

interface MarkdownLinkContext {
  listedFilesOnly?: boolean;
  resolveListedPath?: (path: string) => string | null;
  openFile: (path: string, fragment?: string) => void;
  files: Set<string>;
  projectPath?: string;
  /** 只读阅读面（归档历史）：文件/文档目标保留可见文本，但不生成可点入口。
   *  归档页没有会话上下文与授权预览端点——不得冒充可点链接，也不触发读取。 */
  readOnly?: boolean;
  /** C13：当前正文所属消息身份 + 会话身份；点击时构造单一地址表示上报。 */
  messageId?: string;
  artifactIdentity?: {
    sessionId: string;
    agentType: string;
    hostId?: string;
  };
  onArtifactReference?: (address: ArtifactAddress) => void;
}

/** C13：点击正文链接 → 单一地址（T09 `ArtifactAddress` 单一形状，含
 *  messageId/fragment/nodeIdentity），供反查精确定位。nodeIdentity=body 时
 *  SessionDetail 的 `jumpHitNode` 按 `data-file-fragment` + `data-node-index`
 *  选中同消息同路径的那一处，而不是永远取最后一个同路径节点。 */
function reportArtifactReference(
  context: MarkdownLinkContext,
  path: string,
  fragment: string | null,
  nodeIndex: number | null
): void {
  if (context.artifactIdentity === undefined || context.onArtifactReference === undefined) return;
  const address: ArtifactAddress = {
    ...context.artifactIdentity,
    path,
    nodeIdentity: bodyNodeIdentity(nodeIndex),
  };
  if (context.messageId !== undefined) address.messageId = context.messageId;
  if (fragment !== null && fragment !== "") address.fragment = fragment;
  context.onArtifactReference(address);
}

const MarkdownLinks = createContext<MarkdownLinkContext | null>(null);

const MarkdownAnchor: NonNullable<Components["a"]> = ({ href, children, node, ...props }) => {
  const context = useContext(MarkdownLinks);
  if (!context)
    return (
      <a {...props} href={href}>
        {children}
      </a>
    );
  const nodeIndex = nodeIndexOf(node);
  const internalPath =
    node?.properties?.dataTuvisFilePath ?? node?.properties?.["data-tuvis-file-path"];
  if (typeof internalPath === "string") {
    const rawFragment =
      node?.properties?.dataTuvisFragment ?? node?.properties?.["data-tuvis-fragment"];
    const fragment = typeof rawFragment === "string" && rawFragment ? rawFragment : null;
    if (
      context.readOnly === true ||
      (context.listedFilesOnly && !context.files.has(internalPath))
    ) {
      // 归档只读：保留链接文本、目标、片段与节点序号（data 属性供将来授权预览/
      // 反查接线），不生成按钮。
      return (
        <span
          data-testid="file-link-readonly"
          data-file-path={internalPath}
          data-file-fragment={fragment ?? undefined}
          data-node-index={nodeIndex ?? undefined}
          className="break-all"
        >
          {Children.count(children) === 0 ? internalPath : children}
        </span>
      );
    }
    return (
      <button
        type="button"
        data-testid="file-link"
        aria-label={props["aria-label"] ? internalPath : undefined}
        data-file-path={internalPath}
        data-file-fragment={fragment ?? undefined}
        data-node-index={nodeIndex ?? undefined}
        className="inline text-left break-all text-blue-600 underline underline-offset-2 data-[jump-node=true]:rounded data-[jump-node=true]:bg-amber-500/40 dark:text-blue-400"
        onClick={() => {
          reportArtifactReference(context, internalPath, fragment, nodeIndex);
          if (fragment) context.openFile(internalPath, fragment);
          else context.openFile(internalPath);
        }}
      >
        {Children.count(children) === 0 ? internalPath : children}
      </button>
    );
  }
  const resolved = resolveDocHref(
    href,
    context.listedFilesOnly ? undefined : context.projectPath,
    context.files
  );
  const docPath =
    resolved !== null && !context.files.has(resolved)
      ? (context.resolveListedPath?.(resolved) ?? resolved)
      : resolved;
  if (docPath !== null) {
    const fragment = linkFragment(href);
    if (context.readOnly === true || (context.listedFilesOnly && !context.files.has(docPath))) {
      return (
        <span
          data-testid="doc-link-readonly"
          data-file-path={docPath}
          data-file-fragment={fragment ?? undefined}
          data-node-index={nodeIndex ?? undefined}
          className="break-all"
        >
          {Children.count(children) === 0 ? docPath : children}
        </span>
      );
    }
    return (
      <button
        type="button"
        data-testid="doc-link"
        aria-label={props["aria-label"] ? docPath : undefined}
        data-file-path={docPath}
        data-file-fragment={fragment ?? undefined}
        data-node-index={nodeIndex ?? undefined}
        className="inline cursor-pointer break-all text-blue-600 underline underline-offset-2 data-[jump-node=true]:rounded data-[jump-node=true]:bg-amber-500/40 dark:text-blue-400"
        onClick={() => {
          reportArtifactReference(context, docPath, fragment, nodeIndex);
          if (fragment) context.openFile(docPath, fragment);
          else context.openFile(docPath);
        }}
      >
        {Children.count(children) === 0 ? docPath : children}
      </button>
    );
  }
  const footnote =
    node?.properties?.dataFootnoteRef !== undefined ||
    node?.properties?.dataFootnoteBackref !== undefined ||
    node?.properties?.["data-footnote-ref"] !== undefined ||
    node?.properties?.["data-footnote-backref"] !== undefined;
  return (
    <a {...props} href={href} {...(footnote ? {} : { target: "_blank", rel: "noreferrer" })}>
      {Children.count(children) === 0 ? href : children}
    </a>
  );
};

function MessageMarkdown({
  wholePath,
  text,
  sorted,
  projectPath,
  components,
}: {
  text: string;
  sorted: string[];
  wholePath: boolean;
  /** 相对链接解析基准；与反查收集器同一基准，nodeIndex 才不会漂移。 */
  projectPath?: string;
  components: Components;
}) {
  const instanceId = useId().replace(/:/g, "_");
  const labelId = `footnote-label-${instanceId}`;
  const isolateFootnoteLabel = useMemo(
    () => () => (tree: MarkdownNode) => {
      const visit = (node: MarkdownNode) => {
        const properties = node.properties as Record<string, unknown> | undefined;
        if (properties?.id === "footnote-label") properties.id = labelId;
        if (properties?.ariaDescribedBy === "footnote-label") properties.ariaDescribedBy = labelId;
        if (Array.isArray(properties?.ariaDescribedBy)) {
          properties.ariaDescribedBy = properties.ariaDescribedBy.map((id: unknown) =>
            id === "footnote-label" ? labelId : id
          );
        }
        node.children?.forEach(visit);
      };
      visit(tree);
    },
    [labelId]
  );
  return (
    <ReactMarkdown
      remarkPlugins={[
        remarkGfm,
        remarkFileLinks(sorted, projectPath, wholePath),
        remarkIsolateFootnoteIdentifiers,
      ]}
      remarkRehypeOptions={{ clobberPrefix: `user-content-${instanceId}-` }}
      rehypePlugins={[rehypeHighlight, isolateFootnoteLabel]}
      components={components}
      urlTransform={markdownUrlTransform}
    >
      {text}
    </ReactMarkdown>
  );
}

/** 消息渲染器集合（SessionDetail 与 SubagentDetail 共用）。
 *  openFile：正文路径点击回调（两页各自的预览入口）；files：已知路径集（链接化）。 */
export function useMessageRenderers({
  openFile,
  files,
  projectPath,
  artifactIdentity,
  onArtifactReference,
  readOnly = false,
  listedFilesOnly = false,
  windowEntries,
}: {
  openFile: (path: string, fragment?: string) => void;
  files: Set<string>;
  listedFilesOnly?: boolean;
  windowEntries?: readonly SessionFileEntry[];
  /** C13：相对文档链接的基准目录（会话工作区）；缺省时相对链接不猜基准。 */
  projectPath?: string;
  /** C13：会话 + 工具 + 已确认主机身份；给出时点击会额外上报单一地址表示。 */
  artifactIdentity?: {
    sessionId: string;
    agentType: string;
    hostId?: string;
  };
  /** C13：点击正文文件链接时的地址上报（含 messageId）；缺省不上报（既有用法不变）。 */
  onArtifactReference?: (address: ArtifactAddress) => void;
  /** 只读阅读面（归档历史）：Markdown 正文照常渲染，但文件/文档目标不生成可点
   *  入口，计划文件卡也不提供「查看计划」按钮。缺省 false（活会话行为不变）。 */
  readOnly?: boolean;
}) {
  const sorted = sortedPaths(files);
  const resolveListedPath = useMemo(
    () => (windowEntries ? windowFileResolver(projectPath, windowEntries) : undefined),
    [projectPath, windowEntries]
  );
  // ↓ 以下 renderMarkdown / renderLinkifiedText / renderBody 三段 useCallback =
  // SessionDetail 原文整段搬迁（含 #file: 内链拦截 / md-body 排版层 / plan 与
  // plan-file 卡 / extractPlanBody 工具参数升格——所有分支语义与注释原样保留，
  // 此处不重复罗列）。唯一改动：闭包变量 sortedFiles → 本 hook 的 sorted。
  // markdown 渲染（assistant / user 正文）：remark-gfm 表格/删除线 + rehype-highlight
  // 代码块高亮（主题色由 mobile.css 双态内联，见其注释）；#file: 内链拦截为文件按钮。
  // **components 必须 useMemo 稳定**：内联对象会让自定义 a/pre/table 的函数身份每次
  // 渲染都变，React 视作新组件类型 → 整段 markdown 子树（含 file-link 按钮）重挂载，
  // 父层任何异步状态更新都会让点击落在已脱离文档的旧按钮上（F09 引出实测）。
  const markdownComponents = useMemo<Components>(
    () => ({
      a: MarkdownAnchor,
      // fence → 共用可复制块：info string 精确为小写 prompt 的是提示词
      // （纯文本，不参与高亮）；其余（含无语言标记的缩进代码）一律代码块。
      // 代码块把 rehype-highlight 的子节点作为 content 显示，复制文本仍从
      // 同一子树提取（二者 textContent 一致），保持既有语法着色。
      pre: ({ children }) => {
        const codeElement = Children.toArray(children).find((child) => isValidElement(child));
        if (!isValidElement<CodeElementProps>(codeElement)) {
          return <pre className="overflow-x-auto">{children}</pre>;
        }
        const className =
          typeof codeElement.props.className === "string" ? codeElement.props.className : "";
        const isPrompt = /(^|\s)language-prompt(\s|$)/.test(className);
        const text = reactTextContent(codeElement.props.children);
        return (
          <CopyableTextBlock
            kind={isPrompt ? "prompt" : "code"}
            text={text}
            content={isPrompt ? undefined : codeElement.props.children}
          />
        );
      },
      // 表格进入自己的滚动区（窄屏 320px 下页面不横向溢出）；region + 可聚焦
      // 让键盘用户也能滚动长表。行号来自 hast position，用于区分同页多张表。
      table: ({ children, node }) => {
        const line = node?.position?.start.line;
        return (
          <div
            data-testid="markdown-table-scroll"
            role="region"
            aria-label={
              line === undefined
                ? i18n.t("mobile.msgRender.tableRegion")
                : i18n.t("mobile.msgRender.tableRegionAt", { line })
            }
            tabIndex={0}
            className="md-table-scroll max-w-full overflow-x-auto"
          >
            <table>{children}</table>
          </div>
        );
      },
    }),
    []
  );
  /** C13：`messageId` = 本条正文所属消息身份（Codex 投影 id）。给出时点击上报的
   *  地址会携带它，反查因此能精确回到这条消息；旧调用只传 text，行为不变。 */
  const renderMarkdown = useCallback(
    (text: string, messageId?: string) => (
      <MarkdownLinks.Provider
        value={{
          openFile,
          files,
          projectPath,
          readOnly,
          listedFilesOnly,
          resolveListedPath,
          messageId,
          artifactIdentity,
          onArtifactReference,
        }}
      >
        <MessageMarkdown
          text={text}
          sorted={sorted}
          wholePath={listedFilesOnly}
          projectPath={projectPath}
          components={markdownComponents}
        />
      </MarkdownLinks.Provider>
    ),
    [
      markdownComponents,
      sorted,
      openFile,
      files,
      projectPath,
      readOnly,
      listedFilesOnly,
      resolveListedPath,
      artifactIdentity,
      onArtifactReference,
    ]
  );

  // 纯文本链接化渲染（thinking / tool-result：正文常含路径，值得可点）
  const renderLinkifiedText = useCallback(
    (text: string, messageId?: string) => {
      let nodeIndex = 0;
      return linkifySegments(text, sorted, listedFilesOnly).map((seg, i) =>
        seg.type === "text" ? (
          <span key={i}>{seg.value}</span>
        ) : readOnly ? (
          <span key={i}>{seg.value}</span>
        ) : (
          <button
            key={i}
            type="button"
            data-testid="file-link"
            data-file-path={seg.value}
            data-node-index={nodeIndex++}
            className="break-all text-blue-600 underline underline-offset-2 data-[jump-node=true]:rounded data-[jump-node=true]:bg-amber-500/40 dark:text-blue-400"
            onClick={(event) => {
              const index = Number(event.currentTarget.dataset.nodeIndex);
              reportArtifactReference(
                { openFile, files, artifactIdentity, onArtifactReference, messageId },
                seg.value,
                null,
                index
              );
              openFile(seg.value);
            }}
          >
            {seg.value}
          </button>
        )
      );
    },
    [openFile, sorted, files, artifactIdentity, onArtifactReference, readOnly, listedFilesOnly]
  );

  const renderBody = useCallback(
    (m: SessionMessage, messageId?: string) => {
      switch (m.kind) {
        case "assistant":
          return (
            <div className="w-full" data-testid={`assistant-message-${m.seq}`}>
              <div className="md-body text-[length:var(--read-body,14px)]">
                {renderMarkdown(m.content, messageId)}
              </div>
              {m.content !== "" && (
                <div
                  data-testid={`assistant-message-copy-${m.seq}`}
                  className="mt-1.5 flex justify-start"
                >
                  <CopyButton
                    text={m.content}
                    label={i18n.t("mobile.msgRender.copy")}
                    variant="ghost"
                  />
                </div>
              )}
            </div>
          );
        case "user":
          // md-body：markdown 排版层（Bug 5——preflight 拍平标题/列表的修复锚点）
          // 复制按钮由外层容器渲染在用户气泡外侧右下方。
          return (
            <div className="md-body text-[length:var(--read-body,14px)]">
              {renderMarkdown(m.content, messageId)}
            </div>
          );
        case "thinking":
          return (
            <div className="text-[length:var(--read-secondary,13px)] break-words whitespace-pre-wrap text-[var(--mut)]">
              {renderLinkifiedText(m.content, messageId)}
            </div>
          );
        // 2026-11-22 任务 A：OpenCode 的 synthetic 系统提醒（切 agent 时注入的
        // Plan mode 等提示）。后端已剥掉 `<system-reminder>` 标签、默认 collapsed；
        // 这里用弱化样式呈现提醒原文——**不走** assistant 气泡 / markdown 排版，
        // 它不是模型的正式回答。
        case "system-note":
          return (
            <div className="text-xs break-words whitespace-pre-wrap text-[var(--mut)]">
              {m.content}
            </div>
          );
        case "tool-result":
          return (
            <div>
              <pre className="overflow-x-auto rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[length:var(--read-secondary,13px)] break-words whitespace-pre-wrap text-[var(--tx)]">
                {renderLinkifiedText(m.content, messageId)}
              </pre>
              {m.content !== "" && (
                <div className="mt-1 flex justify-end">
                  <CopyButton text={m.content} label={i18n.t("mobile.msgRender.copy")} />
                </div>
              )}
            </div>
          );
        case "plan": {
          // T1 一等计划卡片：后端已把 ExitPlanMode 形态（input.plan 非空）升格为
          // kind="plan"，content 即计划 markdown 本体——无需 extractPlanBody，
          // 直接渲染；恒展开（isCollapsed/isToggleable 豁免总结模式折叠）。
          // 旧存量会话里未升格的 ExitPlanMode tool-call 仍走下方 extractPlanBody 分支
          return (
            <div
              data-testid={`plan-${m.seq}`}
              className="rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[length:var(--read-body,14px)] text-[var(--tx)]"
            >
              <div className="mb-1 flex items-center justify-between gap-2">
                <p className="min-w-0 truncate text-[length:var(--read-meta,12px)] font-medium tracking-wide text-[var(--mut)] uppercase">
                  {i18n.t("mobile.msgRender.planLabel")}
                </p>
                <CopyButton text={m.content} label={i18n.t("mobile.msgRender.copyPlan")} />
              </div>
              {/* 丁T5 修复（问题 11 的真实断点）：计划卡此前**漏挂** `.md-body` 排版层
                  ——Tailwind v4 preflight 把 h1-h6 的字号/字重与 ul/ol 的 list-style
                  全部重置（见 mobile.css 排版层注释），故计划正文里的 `###` 小标题与
                  `-` 列表在这张卡上被**拍平成正文**。
                  **订正（复评 F6-1）**：实际是「普通消息卡挂了，**计划卡与工具参数升格
                  卡都没挂**」——本文件里三张用 `renderMarkdown` 的卡中只有
                  `case "assistant"` 挂了 `.md-body`；下面 `case "tool-call"` 的升格支
                  （claude ExitPlanMode 走的那条，即任务书问题 11 点名的路径）同样漏挂，
                  本次两张一起补齐。
                  真机证据：本机 rollout `~/.codex/sessions/2026/09/21/
                  rollout-2026-09-21T17-38-17-…jsonl` 行 115 的计划含 4 个 `###` 小标题
                  + 14 行列表——正是任务书问题 11 说的「markdown 不完整」。 */}
              <div className="md-body">{renderMarkdown(m.content, messageId)}</div>
            </div>
          );
        }
        case "plan-file": {
          // T7 计划文件卡：后端从工具结果/正文里识别出计划文件引用（如 kimi 的
          // "Wrote 4263 bytes to …/plans/x.md"）→ 补一张 kind="plan-file" 消息，
          // content = 文件路径。卡片显示文件名 + 「查看计划」按钮 → 走既有文件预览
          // 面板（后端豁免面已放行 kimi 的 agents/main/plans 子树）。
          const full = m.content;
          const name = full.split(/[\\/]/).pop() || full;
          return (
            <div
              data-testid={`plan-file-${m.seq}`}
              className="rounded-lg border border-emerald-500/40 bg-emerald-500/5 p-2 text-[length:var(--read-secondary,13px)]"
            >
              <p className="mb-1 text-[length:var(--read-meta,12px)] font-medium tracking-wide text-emerald-700 uppercase dark:text-emerald-400">
                {i18n.t("mobile.msgRender.planFileLabel")}
              </p>
              <div className="flex items-center gap-2">
                <span
                  data-testid={`plan-file-name-${m.seq}`}
                  className="min-w-0 flex-1 truncate font-mono text-[var(--tx)]"
                  title={full}
                >
                  {name}
                </span>
                {/* 归档只读：没有授权预览端点，不渲染死按钮（文件名仍可见）。 */}
                {!readOnly && (!listedFilesOnly || files.has(full)) && (
                  <button
                    type="button"
                    data-testid={`plan-file-open-${m.seq}`}
                    className="shrink-0 rounded-md bg-emerald-600 px-2 py-0.5 text-[length:var(--read-meta,12px)] font-medium text-white hover:bg-emerald-700"
                    data-file-path={full}
                    onClick={() => {
                      reportArtifactReference(
                        { openFile, files, artifactIdentity, onArtifactReference, messageId },
                        full,
                        null,
                        null
                      );
                      openFile(full);
                    }}
                  >
                    {i18n.t("mobile.msgRender.openPlan")}
                  </button>
                )}
              </div>
            </div>
          );
        }
        case "tool-call": {
          // 计划类工具（ExitPlanMode / zcode 同形）：plan 字段是整篇 markdown，
          // 抽出来走 markdown 渲染；其余工具按 C14 投影：合法 JSON 两空格缩进，
          // 非法/超长/普通文本原样降级，复制仍取原串。
          const rawArgs = typeof m.toolArgs === "string" && m.toolArgs !== "" ? m.toolArgs : null;
          const planBody = rawArgs !== null ? extractPlanBody(rawArgs) : null;
          const argsView = rawArgs !== null ? formatToolArgs(rawArgs) : null;
          return (
            <div className="space-y-1">
              <p className="text-[length:var(--read-secondary,13px)] font-medium text-[var(--tx)]">
                {m.toolName
                  ? i18n.t("mobile.msgRender.toolCall", { name: m.toolName })
                  : i18n.t("mobile.msgRender.toolCallGeneric")}
              </p>
              {argsView !== null && planBody === null && (
                <div
                  data-testid={`tool-args-${m.seq}`}
                  data-format={argsView.format}
                  className="rounded-lg bg-[var(--cbg)] p-2 text-[length:var(--read-secondary,13px)] text-[var(--tx)]"
                >
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <p className="min-w-0 truncate text-[length:var(--read-meta,12px)] font-medium tracking-wide text-[var(--mut)] uppercase">
                      {i18n.t("mobile.msgRender.toolArgsLabel")}
                    </p>
                    <CopyButton
                      text={argsView.original}
                      label={i18n.t("mobile.msgRender.copyToolArgs")}
                      showOriginalOnFailure
                    />
                  </div>
                  {/* 长值局部换行（不撑宽会话）；JSON 由 formatToolArgs 两空格缩进。 */}
                  <pre className="max-h-[40dvh] overflow-y-auto font-mono text-[length:var(--read-secondary,13px)] break-words whitespace-pre-wrap">
                    {argsView.display}
                  </pre>
                </div>
              )}
              {planBody !== null && rawArgs !== null && (
                <div
                  data-testid={`tool-args-${m.seq}`}
                  className="rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[length:var(--read-body,14px)] text-[var(--tx)]"
                >
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <p className="min-w-0 truncate text-[length:var(--read-meta,12px)] font-medium tracking-wide text-[var(--mut)] uppercase">
                      {i18n.t("mobile.msgRender.planLabel")}
                    </p>
                    {/* UI-4/C14：计划正文与原始参数是两份事实——「复制计划」只取
                        plan 字段；「复制原文」逐字取整串 toolArgs（含额外字段、
                        转义与空白），不复制格式化展示。 */}
                    <span className="flex min-w-0 flex-wrap items-center justify-end gap-1.5">
                      <CopyButton text={planBody} label={i18n.t("mobile.msgRender.copyPlan")} />
                      <span data-testid={`tool-args-original-${m.seq}`}>
                        <CopyButton
                          text={rawArgs}
                          label={i18n.t("mobile.msgRender.copyToolArgs")}
                          showOriginalOnFailure
                        />
                      </span>
                    </span>
                  </div>
                  {/* 丁T5 复评 F6-1：本支（**工具参数升格**——claude 的 ExitPlanMode 走这
                      里，任务书问题 11 点名的路径）与上面的 `case "plan"` 是同一缺陷的
                      两半：都漏挂 `.md-body`，故 `###` 标题与 `-` 列表被 preflight 拍平。
                      本次两张一起补齐。 */}
                  <div className="md-body">{renderMarkdown(planBody, messageId)}</div>
                </div>
              )}
            </div>
          );
        }
        default:
          return <div className="text-[length:var(--read-body,14px)]">{m.content}</div>;
      }
    },
    [
      renderLinkifiedText,
      renderMarkdown,
      openFile,
      readOnly,
      listedFilesOnly,
      files,
      artifactIdentity,
      onArtifactReference,
    ]
  );
  return { renderMarkdown, renderLinkifiedText, renderBody };
}
