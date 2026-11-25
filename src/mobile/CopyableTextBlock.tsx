// 可复制文本块（T02，2026-11-25）：对话中的显式提示词、代码与计划正文。
//
// 契约：
// - 复制输入**只有** text 本身——不裁剪、不拼标题、不转 HTML、不做语法高亮；
// - 成功就近显示 role="status"，失败给出可见提示并保留可选中原文；
// - 块自身负责横向滚动（代码等宽；提示词纯文本换行），不把页面撑宽；
// - 视觉只消费 T01 的语义角色/共享类（surface-tint、ui-button、status-*），
//   不新增皮肤或强调色入口。
import { useCallback, useState, type ReactNode } from "react";
import i18n from "@/i18n";

export type CopyableTextKind = "code" | "prompt" | "plain";

export interface CopyableTextBlockProps {
  kind: CopyableTextKind;
  /** 块内逐字渲染且逐字复制的文本（不做任何裁剪/拼接） */
  text: string;
  /** 块标题；缺省按 kind 取 i18n 文案 */
  title?: string;
  className?: string;
}

type CopyState = "idle" | "copied" | "failed";

/** kind 对应的默认标题与复制按钮文案（均为用户可见文案，走 i18n） */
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

/** 复制动作 + 就近反馈（成功 status / 失败 alert）。
 *  计划卡只需要按钮时也复用它，保证复制语义（text-only）单一来源。 */
export function CopyButton({
  text,
  label,
  className,
}: {
  text: string;
  label: string;
  className?: string;
}) {
  const [state, setState] = useState<CopyState>("idle");

  const copy = useCallback(async () => {
    setState("idle");
    try {
      // 非安全上下文/jsdom 可能没有 clipboard：按失败处理，不伪造成功
      const clipboard = navigator.clipboard;
      if (clipboard === undefined || typeof clipboard.writeText !== "function") {
        setState("failed");
        return;
      }
      await clipboard.writeText(text);
      setState("copied");
    } catch {
      setState("failed");
    }
  }, [text]);

  return (
    <span
      className={`inline-flex min-w-0 flex-wrap items-center justify-end gap-1.5 ${
        className ?? ""
      }`}
    >
      <button
        type="button"
        data-testid="copy-button"
        aria-label={label}
        className="ui-button shrink-0"
        onClick={() => {
          void copy();
        }}
      >
        {label}
      </button>
      {state === "copied" && (
        <span role="status" data-testid="copy-status" className="status-good text-[11px]">
          {i18n.t("mobile.msgRender.copied")}
        </span>
      )}
      {state === "failed" && (
        <span role="alert" data-testid="copy-failed" className="status-danger text-[11px]">
          {i18n.t("mobile.msgRender.copyFailed")}
        </span>
      )}
    </span>
  );
}

/** 统一的可复制文本块：独立左实边 + 块头（标题/复制）+ 逐字 pre 正文。 */
export function CopyableTextBlock({ kind, text, title, className }: CopyableTextBlockProps) {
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
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-[var(--stroke)] px-2 py-[2px] text-[11px] text-[var(--mut)]">
        <span data-testid="copy-block-title" className="min-w-0 truncate">
          {title ?? copyLabels.title}
        </span>
        <CopyButton text={text} label={copyLabels.action} />
      </div>
      <pre
        data-testid="copy-block-text"
        // 代码：等宽 + 块内横向滚动；提示词/纯文本：保留换行并自动换行，
        // 两者都不依赖页面级横向滚动（320px 单栏基准）。
        className={`m-0 max-w-full overflow-x-auto px-2.5 py-2 text-xs leading-relaxed text-[var(--tx)] ${
          isCode ? "whitespace-pre" : "break-words whitespace-pre-wrap"
        }`}
        style={{ fontFamily: isCode ? "var(--font-mono)" : "var(--font-ui)" }}
      >
        {text}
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
