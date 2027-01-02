import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { expect, test } from "vitest";

const chapters = import.meta.glob<string>("../../docs/product/manual/en/*.md", {
  eager: true,
  query: "?raw",
  import: "default",
});

test("review stamps do not appear in the public English manual", () => {
  // DocsArticlePage on tuvis-website removes the H1 and uses react-markdown +
  // remark-gfm without allowing raw HTML. A bare HTML comment becomes visible text.
  expect(Object.keys(chapters).length).toBeGreaterThanOrEqual(13);
  for (const [name, chapter] of Object.entries(chapters)) {
    const body = chapter.replace(/^#\s+.*\n+/, "");
    const html = renderToStaticMarkup(
      createElement(ReactMarkdown, { remarkPlugins: [remarkGfm] }, body)
    );
    expect(html, name).not.toContain("synced-with:");
  }
});
