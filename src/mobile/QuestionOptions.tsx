import { useState, type ReactNode } from "react";
import i18n from "@/i18n";

const PAGE_SIZE = 6;

/** 只保存可见页。题目身份由调用方的 key 指定，答案始终留在原问卷草稿中。 */
export default function QuestionOptions<T>({
  options,
  children,
  ordered = false,
}: {
  options: readonly T[];
  children: (option: T, index: number) => ReactNode;
  ordered?: boolean;
}) {
  const [page, setPage] = useState(0);
  const pages = Math.ceil(options.length / PAGE_SIZE);
  if (pages <= 1) return <>{options.map(children)}</>;
  const current = Math.min(page, pages - 1);
  const start = current * PAGE_SIZE;
  const controls = (
    <div className="flex w-full items-center justify-between gap-2 text-xs">
      <button
        type="button"
        className="min-h-10 px-2 aria-disabled:opacity-50"
        aria-disabled={current === 0}
        onClick={() => current > 0 && setPage(current - 1)}
      >
        {i18n.t("mobile.question.optionsPrev")}
      </button>
      <span aria-live="polite" aria-atomic="true">
        {i18n.t("mobile.question.optionsRange", {
          start: start + 1,
          end: Math.min(start + PAGE_SIZE, options.length),
          total: options.length,
        })}
      </span>
      <button
        type="button"
        className="min-h-10 px-2 aria-disabled:opacity-50"
        aria-disabled={current === pages - 1}
        onClick={() => current < pages - 1 && setPage(current + 1)}
      >
        {i18n.t("mobile.question.optionsNext")}
      </button>
    </div>
  );
  return (
    <>
      {ordered ? <li className="list-none">{controls}</li> : controls}
      {options
        .slice(start, start + PAGE_SIZE)
        .map((option, index) => children(option, start + index))}
    </>
  );
}
