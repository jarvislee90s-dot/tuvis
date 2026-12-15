import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, it, expect } from "vitest";
import PagedDetail, { detailPages } from "@/mobile/PagedDetail";
afterEach(cleanup);
it("长命令按页展开，保留全部字符，切换内容回到第一页", () => {
  const text = "a".repeat(419) + "🙂" + "\n第二页";
  expect(detailPages(text).join("")).toBe(text);
  const view = render(<PagedDetail text={text} />);
  fireEvent.click(screen.getAllByRole("button")[1]);
  expect(screen.getByText("第二页")).toBeInTheDocument();
  view.rerender(<PagedDetail text={"新内容" + "\n".repeat(11) + "尾页"} />);
  expect(screen.getByText("新内容")).toBeInTheDocument();
  expect(screen.queryByText("尾页")).toBeNull();
});
it("短命令无翻页控件", () => {
  render(<PagedDetail text="echo test" />);
  expect(screen.queryAllByRole("button")).toHaveLength(0);
});
