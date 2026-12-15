import { act, fireEvent, render, renderHook } from "@testing-library/react";
import { Suspense, startTransition, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { resolveDocHref, useMessageRenderers } from "@/mobile/message-render";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("useMessageRenderers：Markdown 文件链接", () => {
  it("Suspense 放弃的新回调不影响已提交文件按钮的点击", async () => {
    const path = "/tmp/proj/a.md";
    const oldOpen = vi.fn();
    const newOpen = vi.fn();
    const attempted = vi.fn();
    const pending = new Promise<never>(() => {});
    let update: (value: boolean) => void = () => {};

    function Content({ next }: { next: boolean }) {
      const { renderMarkdown } = useMessageRenderers({
        openFile: next ? newOpen : oldOpen,
        files: new Set([path]),
      });
      attempted(next);
      return (
        <>
          {renderMarkdown(`[文件](${path})`)}
          <Block next={next} />
        </>
      );
    }
    function Block({ next }: { next: boolean }) {
      if (next) throw pending;
      return null;
    }
    function App() {
      const [next, setNext] = useState(false);
      update = setNext;
      return (
        <Suspense fallback={<span>加载中</span>}>
          <Content next={next} />
        </Suspense>
      );
    }

    const { getByRole, queryByText } = render(<App />);
    const original = getByRole("button", { name: "文件" });
    await act(async () => startTransition(() => update(true)));
    expect(attempted).toHaveBeenCalledWith(true);
    expect(queryByText("加载中")).toBeNull();
    expect(getByRole("button", { name: "文件" })).toBe(original);
    fireEvent.click(original);
    expect(oldOpen).toHaveBeenCalledExactlyOnceWith(path);
    expect(newOpen).not.toHaveBeenCalled();
    await act(async () => update(false));
    fireEvent.click(original);
    expect(oldOpen).toHaveBeenCalledTimes(2);
    expect(newOpen).not.toHaveBeenCalled();
  });
  it("只把可见文本路径变成文件按钮，代码路径仍以代码显示", () => {
    const path = "/tmp/proj/a.md";
    const text = [
      `正文 ${path}`,
      "行内：`" + path + "`",
      "```text\n" + path + "\n```",
      "> ```text\n> " + path + "\n> ````",
    ].join("\n\n");
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile: vi.fn(), files: new Set([path]) })
    );
    const { container } = render(result.current.renderMarkdown(text));

    const links = container.querySelectorAll<HTMLButtonElement>("button[data-file-path]");
    expect(links).toHaveLength(1);
    expect(links[0].dataset.filePath).toBe(path);
    expect(container.querySelector("code")?.textContent).toBe(path);
  });

  it("引用式外链中的已知路径保持为外链，不嵌套文件按钮", () => {
    const path = "/tmp/proj/a.md";
    const text = `[${path}][doc]\n\n[doc]: https://example.com`;
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile: vi.fn(), files: new Set([path]) })
    );
    const { container } = render(result.current.renderMarkdown(text));

    expect(container.querySelectorAll("button[data-file-path]")).toHaveLength(0);
    expect(container.querySelector("a[href='https://example.com']")?.textContent).toBe(path);
  });
});

describe("resolveDocHref：正文文档链接的本地目标解析（C13）", () => {
  it("相对链接以会话工作区为基准拼接，命中已知文件返回规范串", () => {
    const files = new Set(["/repo/docs/design.md"]);
    expect(resolveDocHref("docs/design.md", "/repo", files)).toBe("/repo/docs/design.md");
  });

  it("折叠 ./ 与 ../ 段", () => {
    const files = new Set(["/repo/docs/design.md", "/repo/design.md"]);
    expect(resolveDocHref("./docs/../docs/design.md", "/repo", files)).toBe("/repo/docs/design.md");
    expect(resolveDocHref("../design.md", "/repo/app", files)).toBe("/repo/design.md");
  });

  it("解码 %20 与中文路径后命中已知文件", () => {
    const files = new Set(["/repo/文档/设计 文档.md"]);
    expect(resolveDocHref("文档/设计%20文档.md", "/repo", files)).toBe("/repo/文档/设计 文档.md");
    expect(
      resolveDocHref(
        "%E6%96%87%E6%A1%A3/%E8%AE%BE%E8%AE%A1%20%E6%96%87%E6%A1%A3.md",
        "/repo",
        files
      )
    ).toBe("/repo/文档/设计 文档.md");
  });

  it("POSIX 工作区保留反斜杠文件名候选，Windows 工作区归一分隔符", () => {
    const files = new Set(["/repo/docs/design.md", "C:/repo/docs/design.md"]);
    expect(resolveDocHref("docs\\design.md", "/repo", files)).toBe("/repo/docs\\design.md");
    expect(resolveDocHref("docs\\design.md", "C:\\repo", files)).toBe("C:/repo/docs/design.md");
  });

  it("大小写不一致不猜另一份文件：返回候选串，不借用已知集的异名文件", () => {
    // C13：大小写敏感宿主上，大小写不敏感回落会打开另一份文件；宁可如实未命中。
    const files = new Set(["/repo/Docs/Design.md"]);
    expect(resolveDocHref("docs/design.md", "/repo", files)).toBe("/repo/docs/design.md");
    expect(resolveDocHref("/repo/docs/DESIGN.md", "/elsewhere", files)).toBe(
      "/repo/docs/DESIGN.md"
    );
  });

  it("绝对路径命中返回自身；未命中仍返回该绝对路径", () => {
    const files = new Set(["/repo/docs/design.md"]);
    expect(resolveDocHref("/repo/docs/design.md", "/other", files)).toBe("/repo/docs/design.md");
    expect(resolveDocHref("/repo/missing.md", "/repo", files)).toBe("/repo/missing.md");
  });

  it("相对路径未命中返回候选串，不猜同名文件", () => {
    const files = new Set(["/other/docs/design.md"]);
    expect(resolveDocHref("docs/design.md", "/repo", files)).toBe("/repo/docs/design.md");
  });

  it("页内锚点、纯查询串、scheme 外链一律返回 null", () => {
    const files = new Set(["/repo/docs/design.md"]);
    for (const href of ["#section", "?q=1", "https://example.com/a.md", "mailto:a@example.com"]) {
      expect(resolveDocHref(href, "/repo", files)).toBeNull();
    }
  });

  it("本地链接的片段与查询不进入文件路径", () => {
    const files = new Set(["/repo/docs/design.md"]);
    expect(resolveDocHref("docs/design.md#section", "/repo", files)).toBe("/repo/docs/design.md");
    expect(resolveDocHref("docs/design.md?plain=1", "/repo", files)).toBe("/repo/docs/design.md");
  });

  it("Windows 盘符不被当成外链", () => {
    expect(resolveDocHref("C:\\repo\\a.md", undefined, new Set(["C:/repo/a.md"]))).toBe(
      "C:/repo/a.md"
    );
    expect(resolveDocHref("C:\\repo\\a.md", undefined, new Set())).not.toBeNull();
  });

  it("projectPath 缺省时相对路径不猜基准，也不命中别的文件", () => {
    const files = new Set(["/repo/docs/design.md", "/other/docs/design.md"]);
    const resolved = resolveDocHref("docs/design.md", undefined, files);
    expect(resolved).toBe("docs/design.md");
    expect(files.has(resolved as string)).toBe(false);
  });
});

describe("useMessageRenderers：本地文档链接（C13）", () => {
  it("相对文档链接渲染为 doc-link 蓝链按钮，点击以解析后路径调用 openFile", () => {
    const openFile = vi.fn();
    const files = new Set(["/repo/docs/design.md"]);
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files, projectPath: "/repo" })
    );
    const { container } = render(result.current.renderMarkdown("[标题](docs/design.md)"));

    // 不再退化成移动浏览器可直接导航的外链 <a>
    expect(container.querySelectorAll("a")).toHaveLength(0);
    const link = container.querySelector<HTMLButtonElement>('button[data-testid="doc-link"]');
    expect(link).not.toBeNull();
    expect(link?.textContent).toBe("标题");
    expect(link?.dataset.filePath).toBe("/repo/docs/design.md");
    expect(link?.className).toContain("text-blue-600");
    expect(link?.className).toContain("underline");

    fireEvent.click(link!);
    expect(openFile).toHaveBeenCalledTimes(1);
    expect(openFile).toHaveBeenCalledWith("/repo/docs/design.md");
  });

  it("未命中的相对链接也走 doc-link（候选路径），不退化成宿主导航", () => {
    const openFile = vi.fn();
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile, files: new Set<string>(), projectPath: "/repo" })
    );
    const { container } = render(result.current.renderMarkdown("[缺失](docs/missing.md)"));

    const link = container.querySelector<HTMLButtonElement>('button[data-testid="doc-link"]');
    expect(link).not.toBeNull();
    expect(link?.dataset.filePath).toBe("/repo/docs/missing.md");
    fireEvent.click(link!);
    expect(openFile).toHaveBeenCalledWith("/repo/docs/missing.md");
  });

  it("页内锚点与外链仍是 <a>，不产生 doc-link", () => {
    const files = new Set(["/repo/docs/design.md"]);
    const { result } = renderHook(() =>
      useMessageRenderers({ openFile: vi.fn(), files, projectPath: "/repo" })
    );
    const { container } = render(
      result.current.renderMarkdown(
        "[锚点](#section) [站外](https://example.com/a.md) [邮件](mailto:a@example.com)"
      )
    );

    expect(container.querySelectorAll('button[data-testid="doc-link"]')).toHaveLength(0);
    const anchors = [...container.querySelectorAll("a")];
    expect(anchors.map((a) => a.getAttribute("href"))).toEqual([
      "#section",
      "https://example.com/a.md",
      "mailto:a@example.com",
    ]);
    for (const anchor of anchors) {
      expect(anchor.getAttribute("target")).toBe("_blank");
      expect(anchor.getAttribute("rel")).toBe("noreferrer");
    }
  });

  it("渲染文档链接本身不读取文件（未点击零 fetch）", () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    const { result } = renderHook(() =>
      useMessageRenderers({
        openFile: vi.fn(),
        files: new Set(["/repo/docs/design.md"]),
        projectPath: "/repo",
      })
    );
    render(result.current.renderMarkdown("[标题](docs/design.md)"));

    expect(fetchSpy).not.toHaveBeenCalled();
  });
});
