// UI-2（2026-12-02，返修 2026-12-04）：甲（看板）右缘分隔条。
//
// 设计依据 spec §11.2 / §1.1：甲出现于多栏时，其右缘可用鼠标、触屏和键盘调整；
// 分隔条同时约束甲与相邻栏的最低可用宽度（见 workspace-layout 的 boardPaneWidthRange）。
//
// 与 SplitHandle 的差异：
// - 本组件调**甲栏像素宽度**（不是两栏占比），因为甲栏有 320 CSS px 起测下限；
// - 限幅由 workspace-layout 的纯函数给（两侧最低宽 + 容器可用宽），组件只负责
//   指针/键盘换算并回写期望宽度；
// - 键盘用 ArrowLeft/ArrowRight（甲在左，右方向 = 甲变宽），Shift 加速；
// - 内部分隔条拖动不改外层档位：宽度变化只回写 boardWidth，档位仍由 App 的
//   容器宽度测量决定。
//
// 命中区：可见/布局占位仍是 8px（0.5rem）；粗指针（触屏）用 ::before 向两侧扩展
// 命中区，不改网格列宽。见 mobile.css 的 `.board-split-handle::before`。
import { useCallback, useEffect, useRef } from "react";
import i18n from "@/i18n";
import { BOARD_PANE_KEY_STEP } from "./workspace-layout";

interface BoardSplitHandleProps {
  /** 当前甲栏宽度（CSS px，受控） */
  width: number;
  /** 允许范围（来自 boardPaneWidthRange；不可拖时上层不渲染本组件） */
  min: number;
  max: number;
  /** 键盘方向键步长（CSS px，按实际根字号缩放；缺省 1.5rem@16px = 24px） */
  keyStep?: number;
  /** 拖动回写：已钳制的期望宽度 */
  onWidthChange: (width: number) => void;
  /** 容器尺寸读数（拖动换算的分母/事件源） */
  containerRef: React.RefObject<HTMLElement | null>;
}

interface BoardDragState {
  pointerId: number;
  pos: number;
  width: number;
}

export default function BoardSplitHandle({
  width,
  min,
  max,
  keyStep = BOARD_PANE_KEY_STEP,
  onWidthChange,
  containerRef,
}: BoardSplitHandleProps) {
  /** 只跟踪发起拖动的主指针：第二根手指/另一个鼠标键不得改宽度或提前结束拖动。 */
  const dragRef = useRef<BoardDragState | null>(null);
  const clamp = useCallback((v: number) => Math.min(max, Math.max(min, v)), [max, min]);
  const noRange = max - min <= 0.5;
  const atMin = width <= min + 0.5;
  const atMax = width >= max - 0.5;

  const onPointerDown = useCallback(
    (e: React.PointerEvent<HTMLButtonElement>) => {
      // 拖动进行中忽略后续指针；主按钮（鼠标左键）/触屏/笔一律以 pointerId 锁定。
      if (dragRef.current !== null) return;
      if (e.pointerType === "mouse" && e.button !== 0) return;
      e.preventDefault();
      dragRef.current = { pointerId: e.pointerId, pos: e.clientX, width };
    },
    [width]
  );

  useEffect(() => {
    const onMove = (e: PointerEvent) => {
      const drag = dragRef.current;
      if (!drag || e.pointerId !== drag.pointerId) return;
      if (containerRef.current === null) return;
      // 甲在左：指针右移 = 甲变宽（分隔条跟随指针，与 SplitHandle 同一不变式）
      onWidthChange(clamp(drag.width + (e.clientX - drag.pos)));
    };
    const onUp = (e: PointerEvent) => {
      if (dragRef.current?.pointerId !== e.pointerId) return;
      dragRef.current = null;
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };
  }, [clamp, containerRef, onWidthChange]);

  const onKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLButtonElement>) => {
      const step = e.shiftKey ? keyStep * 4 : keyStep;
      if (e.key === "ArrowRight") {
        e.preventDefault();
        onWidthChange(clamp(width + step));
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        onWidthChange(clamp(width - step));
      } else if (e.key === "Home") {
        e.preventDefault();
        onWidthChange(min);
      } else if (e.key === "End") {
        e.preventDefault();
        onWidthChange(max);
      }
    },
    [clamp, keyStep, max, min, onWidthChange, width]
  );

  return (
    <button
      type="button"
      role="separator"
      aria-orientation="vertical"
      aria-label={i18n.t("mobile.workspace.boardSplitAria")}
      aria-valuenow={Math.round(width)}
      aria-valuemin={Math.round(min)}
      aria-valuemax={Math.round(max)}
      aria-disabled={noRange || undefined}
      data-range={noRange ? "none" : "adjustable"}
      data-at-min={atMin ? "true" : "false"}
      data-at-max={atMax ? "true" : "false"}
      data-testid="board-split-handle"
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      style={{ touchAction: "none" }}
      className="board-split-handle w-2 shrink-0 cursor-col-resize border-0 bg-[var(--stroke)] hover:bg-[var(--btnp)] dark:hover:bg-[var(--btnp)]/60"
    />
  );
}
