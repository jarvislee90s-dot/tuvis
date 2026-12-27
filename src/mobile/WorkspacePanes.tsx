import { useRef, type ReactNode } from "react";
import SplitHandle from "./SplitHandle";

/** 工作区外壳呈现（乙/丙可见性）：由 App 的布局档位决定。 */
export interface SessionDetailPresentation {
  /** 乙（对话）是否可见 */
  conversation: boolean;
  /** 丙（文件/子代理详情）是否可见 */
  detail: boolean;
}

/** 通用工作区外壳（Task 17）：乙（对话）/丙（详情）左右并排，布局由 App 的
 * presentation 决定；两栏常驻挂载（hidden 只切可见性），分栏比例与拖动由
 * 调用方持有并写回会话工作区。SessionDetail 与 AntigravityDetail 共用同一实现。 */
export default function WorkspacePanes({
  presentation,
  ratio,
  onRatioChange,
  conversation,
  detail,
}: {
  presentation: SessionDetailPresentation;
  ratio: number;
  onRatioChange: (ratio: number) => void;
  conversation: ReactNode;
  detail: ReactNode;
}) {
  const splitRef = useRef<HTMLDivElement>(null);
  const both = presentation.conversation && presentation.detail;
  return (
    <div
      ref={splitRef}
      data-testid="workspace-panes"
      data-arrangement="side"
      className="flex min-h-0 flex-1 flex-row"
    >
      <div
        data-testid="pane-conversation"
        hidden={!presentation.conversation}
        className="surface-conversation flex min-h-0 min-w-0 flex-1 flex-col"
      >
        {conversation}
      </div>
      {both && (
        <SplitHandle
          orientation="horizontal"
          ratio={ratio}
          onRatioChange={onRatioChange}
          containerRef={splitRef}
        />
      )}
      <div
        data-testid="pane-detail"
        hidden={!presentation.detail}
        className={`surface-detail flex min-h-0 min-w-0 flex-col overflow-hidden ${
          both ? "shrink-0" : "flex-1"
        }`}
        style={both ? { width: `${ratio * 100}%` } : undefined}
      >
        {detail}
      </div>
    </div>
  );
}
