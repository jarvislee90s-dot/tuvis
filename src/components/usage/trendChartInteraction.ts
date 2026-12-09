import { useLayoutEffect, useState, type RefObject } from "react";

export function useTrendChartWidth(areaRef: RefObject<HTMLDivElement | null>, fallback: number) {
  const [width, setWidth] = useState(fallback);

  useLayoutEffect(() => {
    const area = areaRef.current;
    if (!area) return;
    const update = () => {
      const measured = area.clientWidth || area.getBoundingClientRect().width;
      if (Number.isFinite(measured) && measured > 0) setWidth(measured);
    };
    update();
    if (typeof ResizeObserver !== "undefined") {
      const observer = new ResizeObserver(update);
      observer.observe(area);
      return () => observer.disconnect();
    }
    if (typeof window !== "undefined") {
      window.addEventListener("resize", update);
      return () => window.removeEventListener("resize", update);
    }
    return undefined;
  }, [areaRef]);

  return width;
}

export function handleTrendBucketKey(
  event: { key: string; preventDefault(): void },
  count: number,
  activeIndex: number | null,
  activate: (index: number) => void,
  clear: () => void
) {
  const last = count - 1;
  const moves: Record<string, number> = {
    ArrowLeft: (activeIndex ?? 0) - 1,
    ArrowRight: (activeIndex ?? -1) + 1,
    Home: 0,
    End: last,
  };
  if (event.key in moves) {
    event.preventDefault();
    activate(Math.max(0, Math.min(last, moves[event.key])));
  } else if (event.key === "Escape") {
    event.preventDefault();
    clear();
  }
}
