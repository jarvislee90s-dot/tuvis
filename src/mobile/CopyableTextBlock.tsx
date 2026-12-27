// 可复制文本块（T02，2026-11-25）：对话中的显式提示词、代码与计划正文。
//
// 契约：
// - 复制输入**只有** text 本身——不裁剪、不拼标题、不转 HTML；
// - 显示可用 content（如 rehype-highlight 的 token span），但复制永远只用 text；
// - 提示词始终以纯文本显示，不参与语法高亮；
// - 成功就近显示 role="status"（约 2 秒后自动收起），失败给出可见提示并保留可选中原文；
// - 块自身负责横向滚动（代码等宽；提示词纯文本换行），不把页面撑宽；
// - 视觉只消费 T01 的语义角色/共享类（surface-tint、ui-button、status-*），
//   不新增皮肤或强调色入口。
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";
import i18n from "@/i18n";

export type CopyableTextKind = "code" | "prompt" | "plain";

export interface CopyableTextBlockProps {
  kind: CopyableTextKind;
  /** 复制输入：逐字写入剪贴板（不做任何裁剪/拼接） */
  text: string;
  /** 可选显示内容（如高亮后的 span 树）；缺省逐字渲染 text */
  content?: ReactNode;
  /** 块标题；缺省按 kind 取 i18n 文案 */
  title?: string;
  className?: string;
}

type CopyState = "idle" | "copied" | "failed";

/** 复制成功提示的停留时长；失败提示不自动消失，避免用户还没读到就丢失 */
const COPY_SUCCESS_MS = 2000;

/** 局域网 HTTP 等上下文没有 Clipboard API，沿用用户点击发起普通复制。 */
function copyWithSelection(text: string): boolean {
  if (typeof document.execCommand !== "function") return false;
  const active = document.activeElement;
  const selection = document.getSelection();
  const ranges = selection
    ? Array.from({ length: selection.rangeCount }, (_, index) =>
        selection.getRangeAt(index).cloneRange()
      )
    : [];
  const field = document.createElement("textarea");
  field.value = text;
  field.readOnly = true;
  field.tabIndex = -1;
  field.style.cssText = "position:fixed;top:0;left:0;width:1px;height:1px;opacity:0;";
  // textarea 会规范化部分换行。支持 copy 事件的浏览器用原串作为纯文本载荷。
  field.addEventListener("copy", (event) => {
    if (!event.clipboardData) return;
    event.clipboardData.setData("text/plain", text);
    event.preventDefault();
  });
  document.body.append(field);
  try {
    field.focus({ preventScroll: true });
    field.select();
    field.setSelectionRange(0, field.value.length);
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    field.remove();
    if (active instanceof HTMLElement && active.isConnected) {
      active.focus({ preventScroll: true });
    }
    if (selection) {
      selection.removeAllRanges();
      ranges.forEach((range) => selection.addRange(range));
    }
  }
}

/** kind 对应的默认标题与复制按钮可访问名称（均走 i18n） */
function labels(kind: CopyableTextKind): { title: string; action: string } {
  switch (kind) {
    case "prompt":
      return {
        title: i18n.t("mobile.msgRender.promptLabel"),
        action: i18n.t("mobile.msgRender.copyPrompt"),
      };
    case "code":
      return {
        title: i18n.t("mobile.msgRender.codeLabel"),
        action: i18n.t("mobile.msgRender.copyCode"),
      };
    default:
      return {
        title: i18n.t("mobile.msgRender.plainLabel"),
        action: i18n.t("mobile.msgRender.copy"),
      };
  }
}

/** 取首个非空行做无障碍上下文（过长截断），用于区分页面上多个同类型复制按钮。 */
export function firstLineSnippet(text: string, maxLength = 48): string {
  const line = text
    .split(/\r?\n/)
    .map((part) => part.trim())
    .find((part) => part.length > 0);
  if (line === undefined) return "";
  return line.length > maxLength ? `${line.slice(0, maxLength)}…` : line;
}

/** 复制动作 + 就近反馈（成功 status / 失败 alert）。
 *  计划卡只需要按钮时也复用它，保证复制语义（text-only）单一来源。
 *  context 缺省取 text 首个非空行，避免多个块共用同一个可访问名称。 */
export function CopyButton({
  text,
  label,
  context,
  className,
  showOriginalOnFailure = false,
  failureBelow = false,
  variant = "default",
}: {
  text: string;
  label: string;
  context?: string;
  className?: string;
  showOriginalOnFailure?: boolean;
  /** 仅消息操作行启用。让按键和失败提示分别参加外层布局，提示独占下方一行。 */
  failureBelow?: boolean;
  variant?: "default" | "ghost";
}) {
  const [state, setState] = useState<CopyState>("idle");
  const timerRef = useRef<number | null>(null);
  const aliveRef = useRef(true);

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  // 卸载时清理客服端计时器，并阻止迟到的剪贴板 Promise 再写状态。
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      clearTimer();
    };
  }, [clearTimer]);

  const copy = useCallback(async () => {
    clearTimer();
    setState("idle");
    let copied = false;
    try {
      const clipboard = navigator.clipboard;
      if (typeof clipboard?.writeText === "function") {
        await clipboard.writeText(text);
        copied = true;
      }
    } catch {
      // 部分浏览器提供 API 但拒绝写入，仍可尝试选择文本复制。
    }
    if (!aliveRef.current) return;
    if (!copied && !copyWithSelection(text)) {
      setState("failed");
      return;
    }
    setState("copied");
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      if (aliveRef.current) setState("idle");
    }, COPY_SUCCESS_MS);
  }, [clearTimer, text]);

  const snippet = context?.trim() || firstLineSnippet(text);
  const accessibleName = snippet ? `${label}: ${snippet}` : label;

  return (
    <span
      className={
        failureBelow
          ? "contents"
          : `inline-flex min-w-0 flex-wrap items-center justify-end gap-1.5 ${className ?? ""}`
      }
    >
      <button
        type="button"
        data-testid="copy-button"
        aria-label={accessibleName}
        className={
          variant === "ghost"
            ? "inline-flex shrink-0 cursor-pointer items-center justify-center rounded-md p-1 text-[var(--mut)] transition-colors hover:bg-[var(--cb)]/50 hover:text-[var(--tx)] focus-visible:ring-2 focus-visible:ring-[var(--btnp)] focus-visible:outline-none"
            : "ui-button shrink-0"
        }
        onClick={() => {
          void copy();
        }}
      >
        {state === "copied" ? (
          <Check data-testid="copy-check" size={14} aria-hidden="true" />
        ) : (
          <Copy data-testid="copy-icon" size={14} aria-hidden="true" />
        )}
      </button>
      {state === "copied" && (
        <span role="status" data-testid="copy-status" className="sr-only">
          {i18n.t("mobile.msgRender.copied")}
        </span>
      )}
      {state === "failed" && (
        <>
          <span
            role="alert"
            data-testid="copy-failed"
            className={`status-danger text-[length:var(--read-meta,12px)] ${failureBelow ? "order-last min-w-0 basis-full leading-normal [overflow-wrap:anywhere] whitespace-normal" : ""}`}
          >
            {i18n.t("mobile.msgRender.copyFailed")}
          </span>
          {showOriginalOnFailure && (
            <span className="block w-full break-all whitespace-pre-wrap select-text">{text}</span>
          )}
        </>
      )}
    </span>
  );
}

/** 统一的可复制文本块：独立左实边 + 块头（标题/复制）+ 逐字 pre 正文。 */
export function CopyableTextBlock({
  kind,
  text,
  content,
  title,
  className,
}: CopyableTextBlockProps) {
  const copyLabels = labels(kind);
  const isCode = kind === "code";
  return (
    <div
      data-testid="copy-block"
      data-kind={kind}
      className={`copy-block surface-tint my-2 max-w-full min-w-0 rounded-[6px_9px_9px_6px] border border-l-[3px] border-[var(--stroke)] text-[var(--tx)] ${
        className ?? ""
      }`}
    >
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-[var(--stroke)] px-2 py-[2px] text-[length:var(--read-meta,12px)] text-[var(--mut)]">
        <span data-testid="copy-block-title" className="min-w-0 truncate">
          {title ?? copyLabels.title}
        </span>
        {/* title 作为可访问上下文；缺省由 CopyButton 取 text 首个非空行 */}
        <CopyButton text={text} label={copyLabels.action} context={title} />
      </div>
      <pre
        data-testid="copy-block-text"
        // 代码：等宽 + 块内横向滚动，content 可携带高亮 span；提示词/纯文本：
        // 只渲染 text，保留换行并自动换行。两者都不依赖页面级横向滚动。
        className={`m-0 max-w-full overflow-x-auto px-2.5 py-2 text-sm leading-relaxed text-[var(--tx)] ${
          isCode ? "whitespace-pre" : "break-words whitespace-pre-wrap"
        }`}
        style={{ fontFamily: isCode ? "var(--font-mono)" : "var(--font-ui)" }}
      >
        {content ?? text}
      </pre>
    </div>
  );
}

/** 提取 React 子节点中的纯文本（rehype-highlight 会把代码拆成 span）。
 *  只取文本、绝不转 HTML；用于把 Markdown fence 原文交给复制块。 */
export function reactTextContent(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(reactTextContent).join("");
  if (typeof node === "object" && node !== null && "props" in node) {
    return reactTextContent((node as { props?: { children?: ReactNode } }).props?.children);
  }
  return "";
}
