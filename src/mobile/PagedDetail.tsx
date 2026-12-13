import { useState, type ReactNode } from "react";
import i18n from "@/i18n";

// 逐字符保留原文（含换行、空格和组合命令），避免在截断的 Markdown 中误解代码。
export function detailPages(text: string): string[] {
  const pages: string[] = [];
  let part = "",
    lines = 1;
  for (const char of text) {
    if (part.length >= 420 || lines > 10) {
      pages.push(part);
      part = "";
      lines = 1;
    }
    part += char;
    if (char === "\n") lines++;
  }
  return [...pages, part];
}

export default function PagedDetail({ text, children }: { text: string; children?: ReactNode }) {
  const pages = detailPages(text);
  const [cursor, setCursor] = useState({ text, page: 0 });
  const page = cursor.text === text ? cursor.page : 0;
  if (pages.length === 1 && children != null) return <>{children}</>;
  return (
    <div className="min-w-0">
      {pages.length > 1 && (
        <div className="flex items-center justify-between text-xs text-[var(--tx)]">
          <button
            type="button"
            className="ui-button"
            disabled={!page}
            onClick={() => setCursor({ text, page: page - 1 })}
          >
            {i18n.t("mobile.question.optionsPrev")}
          </button>
          <span aria-live="polite">
            {page + 1} / {pages.length}
          </span>
          <button
            type="button"
            className="ui-button"
            disabled={page === pages.length - 1}
            onClick={() => setCursor({ text, page: page + 1 })}
          >
            {i18n.t("mobile.question.optionsNext")}
          </button>
        </div>
      )}
      <pre className="my-1 rounded-lg bg-[var(--input-surface)] p-2 font-mono text-xs break-all whitespace-pre-wrap text-[var(--tx)]">
        {pages[page]}
      </pre>
    </div>
  );
}
