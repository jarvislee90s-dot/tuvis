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
import type { SessionMessage } from "./api";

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
export function linkifySegments(text: string, files: string[]): LinkSegment[] {
  let segments: LinkSegment[] = [{ type: "text", value: text }];
  for (const p of files) {
    if (!p) continue;
    const next: LinkSegment[] = [];
    for (const seg of segments) {
      if (seg.type !== "text" || !seg.value.includes(p)) {
        next.push(seg);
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

/** remark 插件：只把可见 Markdown 文本节点中的已知路径改成文件链接。 */
export function remarkFileLinks(files: string[]) {
  return () => (tree: MarkdownNode, file: { value: unknown }) => {
    const source = typeof file.value === "string" ? file.value : "";
    const definitions = new Map<string, string | null>();
    const collect = (node: MarkdownNode) => {
      if (node.type === "definition" && typeof node.identifier === "string") {
        const id = node.identifier.toLowerCase();
        if (!definitions.has(id)) definitions.set(id, sourceUncHref(node, source));
      }
      node.children?.forEach(collect);
    };
    collect(tree);
    const transform = (node: MarkdownNode): MarkdownNode[] => {
      if (node.type === "link" || node.type === "linkReference") {
        const raw =
          node.type === "link"
            ? sourceUncHref(node, source)
            : typeof node.identifier === "string"
              ? (definitions.get(node.identifier.toLowerCase()) ?? null)
              : null;
        const path = raw === null ? null : resolveDocHref(raw, undefined, new Set(files));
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
        return linkifySegments(node.value, files).map((segment): MarkdownNode =>
          segment.type === "file"
            ? {
                type: "link",
                url: `#file:${encodeURIComponent(segment.value)}`,
                title: null,
                data: { hProperties: { "data-tuvis-file-path": segment.value } },
                children: [{ type: "text", value: segment.value }],
              }
            : { type: "text", value: segment.value }
        );
      }
      if (node.children !== undefined) node.children = node.children.flatMap(transform);
      return [node];
    };
    if (tree.children !== undefined) tree.children = tree.children.flatMap(transform);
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

/** 与正文渲染使用相同的 Markdown 解析器和目标规则收集可定位文件。 */
export function markdownFileReferences(
  text: string,
  files: ReadonlySet<string>,
  projectPath?: string
): string[] {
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
  const result: string[] = [];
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
      if (resolved !== null && files.has(resolved)) result.push(resolved);
      // 标签内的普通文字不会再次链接化，但脚注引用仍会渲染到文末。
      node.children?.forEach(collectFootnoteReferences);
      return;
    }
    if (node.type === "text" && typeof node.value === "string") {
      for (const segment of linkifySegments(node.value, paths)) {
        if (segment.type === "file") result.push(segment.value);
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

interface MarkdownLinkContext {
  openFile: (path: string, fragment?: string) => void;
  files: Set<string>;
  projectPath?: string;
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
  const internalPath =
    node?.properties?.dataTuvisFilePath ?? node?.properties?.["data-tuvis-file-path"];
  if (typeof internalPath === "string") {
    return (
      <button
        type="button"
        data-testid="file-link"
        aria-label={props["aria-label"] ? internalPath : undefined}
        data-file-path={internalPath}
        className="inline text-left break-all text-blue-600 underline underline-offset-2 data-[jump-node=true]:rounded data-[jump-node=true]:bg-amber-500/40 dark:text-blue-400"
        onClick={() => {
          const fragment =
            node?.properties?.dataTuvisFragment ?? node?.properties?.["data-tuvis-fragment"];
          if (typeof fragment === "string" && fragment) context.openFile(internalPath, fragment);
          else context.openFile(internalPath);
        }}
      >
        {Children.count(children) === 0 ? internalPath : children}
      </button>
    );
  }
  const docPath = resolveDocHref(href, context.projectPath, context.files);
  if (docPath !== null) {
    return (
      <button
        type="button"
        data-testid="doc-link"
        aria-label={props["aria-label"] ? docPath : undefined}
        data-file-path={docPath}
        className="inline cursor-pointer break-all text-blue-600 underline underline-offset-2 data-[jump-node=true]:rounded data-[jump-node=true]:bg-amber-500/40 dark:text-blue-400"
        onClick={() => {
          const fragment = href?.split("#").slice(1).join("#");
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
  text,
  sorted,
  components,
}: {
  text: string;
  sorted: string[];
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
      remarkPlugins={[remarkGfm, remarkFileLinks(sorted), remarkIsolateFootnoteIdentifiers]}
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
}: {
  openFile: (path: string, fragment?: string) => void;
  files: Set<string>;
  /** C13：相对文档链接的基准目录（会话工作区）；缺省时相对链接不猜基准。 */
  projectPath?: string;
}) {
  const sorted = sortedPaths(files);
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
  const renderMarkdown = useCallback(
    (text: string) => (
      <MarkdownLinks.Provider value={{ openFile, files, projectPath }}>
        <MessageMarkdown text={text} sorted={sorted} components={markdownComponents} />
      </MarkdownLinks.Provider>
    ),
    [markdownComponents, sorted, openFile, files, projectPath]
  );

  // 纯文本链接化渲染（thinking / tool-result：正文常含路径，值得可点）
  const renderLinkifiedText = useCallback(
    (text: string) =>
      linkifySegments(text, sorted).map((seg, i) =>
        seg.type === "text" ? (
          <span key={i}>{seg.value}</span>
        ) : (
          <button
            key={i}
            type="button"
            data-testid="file-link"
            data-file-path={seg.value}
            className="break-all text-blue-600 underline underline-offset-2 data-[jump-node=true]:rounded data-[jump-node=true]:bg-amber-500/40 dark:text-blue-400"
            onClick={() => openFile(seg.value)}
          >
            {seg.value}
          </button>
        )
      ),
    [openFile, sorted]
  );

  const renderBody = useCallback(
    (m: SessionMessage) => {
      switch (m.kind) {
        case "assistant":
        case "user":
          // md-body：markdown 排版层（Bug 5——preflight 拍平标题/列表的修复锚点）
          return <div className="md-body text-sm">{renderMarkdown(m.content)}</div>;
        case "thinking":
          return (
            <div className="text-xs break-words whitespace-pre-wrap text-[var(--mut)]">
              {renderLinkifiedText(m.content)}
            </div>
          );
        case "tool-result":
          return (
            <pre className="overflow-x-auto rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2 text-xs break-words whitespace-pre-wrap text-[var(--tx)]">
              {renderLinkifiedText(m.content)}
            </pre>
          );
        case "plan": {
          // T1 一等计划卡片：后端已把 ExitPlanMode 形态（input.plan 非空）升格为
          // kind="plan"，content 即计划 markdown 本体——无需 extractPlanBody，
          // 直接渲染；恒展开（isCollapsed/isToggleable 豁免总结模式折叠）。
          // 旧存量会话里未升格的 ExitPlanMode tool-call 仍走下方 extractPlanBody 分支
          return (
            <div
              data-testid={`plan-${m.seq}`}
              className="rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2 text-xs text-[var(--tx)]"
            >
              <div className="mb-1 flex items-center justify-between gap-2">
                <p className="min-w-0 truncate text-[11px] font-medium tracking-wide text-[var(--mut)] uppercase">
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
              <div className="md-body">{renderMarkdown(m.content)}</div>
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
              className="rounded-lg border border-emerald-500/40 bg-emerald-500/5 p-2 text-xs"
            >
              <p className="mb-1 text-[11px] font-medium tracking-wide text-emerald-700 uppercase dark:text-emerald-400">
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
                <button
                  type="button"
                  data-testid={`plan-file-open-${m.seq}`}
                  className="shrink-0 rounded-md bg-emerald-600 px-2 py-0.5 text-[11px] font-medium text-white hover:bg-emerald-700"
                  onClick={() => openFile(full)}
                >
                  {i18n.t("mobile.msgRender.openPlan")}
                </button>
              </div>
            </div>
          );
        }
        case "tool-call": {
          // 计划类工具（ExitPlanMode / zcode 同形）：plan 字段是整篇 markdown，
          // 抽出来走 markdown 渲染；其余工具按 C14 投影：合法 JSON 两空格缩进，
          // 非法/超长/普通文本原样降级，复制仍取原串。
          const planBody = m.toolArgs ? extractPlanBody(m.toolArgs) : null;
          const argsView = m.toolArgs ? formatToolArgs(m.toolArgs) : null;
          return (
            <div className="space-y-1">
              <p className="text-xs font-medium text-[var(--tx)]">
                {m.toolName
                  ? i18n.t("mobile.msgRender.toolCall", { name: m.toolName })
                  : i18n.t("mobile.msgRender.toolCallGeneric")}
              </p>
              {argsView !== null && planBody === null && (
                <div
                  data-testid={`tool-args-${m.seq}`}
                  data-format={argsView.format}
                  className="rounded-lg bg-[var(--cbg)] p-2 text-xs text-[var(--tx)]"
                >
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <p className="min-w-0 truncate text-[11px] font-medium tracking-wide text-[var(--mut)] uppercase">
                      {i18n.t("mobile.msgRender.toolArgsLabel")}
                    </p>
                    <CopyButton
                      text={argsView.original}
                      label={i18n.t("mobile.msgRender.copyToolArgs")}
                      showOriginalOnFailure
                    />
                  </div>
                  {/* 长值局部换行（不撑宽会话）；JSON 由 formatToolArgs 两空格缩进。 */}
                  <pre className="max-h-[40dvh] overflow-y-auto font-mono break-words whitespace-pre-wrap">
                    {argsView.display}
                  </pre>
                </div>
              )}
              {planBody !== null && (
                <div
                  data-testid={`tool-args-${m.seq}`}
                  className="rounded-lg border border-[var(--cb)] bg-[var(--cbg)] p-2 text-xs text-[var(--tx)]"
                >
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <p className="min-w-0 truncate text-[11px] font-medium tracking-wide text-[var(--mut)] uppercase">
                      {i18n.t("mobile.msgRender.planLabel")}
                    </p>
                    <CopyButton text={planBody} label={i18n.t("mobile.msgRender.copyPlan")} />
                  </div>
                  {/* 丁T5 复评 F6-1：本支（**工具参数升格**——claude 的 ExitPlanMode 走这
                      里，任务书问题 11 点名的路径）与上面的 `case "plan"` 是同一缺陷的
                      两半：都漏挂 `.md-body`，故 `###` 标题与 `-` 列表被 preflight 拍平。
                      本次两张一起补齐。 */}
                  <div className="md-body">{renderMarkdown(planBody)}</div>
                </div>
              )}
            </div>
          );
        }
        default:
          return <div className="text-sm">{m.content}</div>;
      }
    },
    [renderLinkifiedText, renderMarkdown, openFile]
  );
  return { renderMarkdown, renderLinkifiedText, renderBody };
}
