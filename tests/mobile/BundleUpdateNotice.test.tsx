import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import BundleUpdateNotice from "@/mobile/BundleUpdateNotice";

const script = (hash: string) =>
  `<script type="module" crossorigin src="/m/assets/mobile-${hash}.js"></script>`;
const html = (body: string) =>
  new Response(body, { headers: { "Content-Type": "text/html; charset=utf-8" } });
const read = vi.fn();
const reload = vi.fn();
const loaded = document.createElement("script");
loaded.type = "module";
loaded.src = "/m/assets/mobile-old.js";

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  document.head.append(loaded);
  vi.stubGlobal("fetch", read);
  read.mockResolvedValueOnce(html(script("new")));
});
afterEach(() => {
  cleanup();
  loaded.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  read.mockReset();
  reload.mockReset();
});
async function foreground() {
  await act(async () => {
    fireEvent(document, new Event("visibilitychange"));
  });
}
async function online() {
  await act(async () => {
    fireEvent(window, new Event("online"));
  });
}
it("checks only the shell, throttles foreground and reconnect, preserves input until confirmation", async () => {
  const now = vi.spyOn(performance, "now").mockReturnValue(100);
  const confirm = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
  render(
    <>
      <textarea defaultValue="draft" />
      <BundleUpdateNotice reload={reload} />
    </>
  );
  expect(read).not.toHaveBeenCalled();
  await foreground();
  expect(read).toHaveBeenCalledWith(
    "/m/",
    expect.objectContaining({ cache: "no-store", mode: "same-origin", redirect: "error" })
  );
  await online();
  expect(read).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("status")).toHaveTextContent("看板有新版本");
  expect(reload).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("刷新"));
  expect(confirm).toHaveBeenCalledWith(expect.stringContaining("未保存的输入"));
  expect(screen.getByRole("textbox")).toHaveValue("draft");
  expect(reload).not.toHaveBeenCalled();
  await act(async () => {
    await i18n.changeLanguage("en");
  });
  expect(screen.getByRole("status")).toHaveTextContent("A board update is available");
  fireEvent.click(screen.getByText("Reload"));
  expect(reload).toHaveBeenCalledTimes(1);
  now.mockReturnValue(60101);
  read.mockResolvedValueOnce(html(script("old")));
  await online();
  expect(screen.queryByRole("status")).toBeNull();
});
it("dismisses this version and checks a new version later", async () => {
  const now = vi.spyOn(performance, "now").mockReturnValue(0);
  render(<BundleUpdateNotice reload={reload} />);
  await online();
  fireEvent.click(screen.getByText("稍后"));
  now.mockReturnValue(61000);
  read.mockResolvedValueOnce(html(script("new")));
  await foreground();
  expect(screen.queryByRole("status")).toBeNull();
  now.mockReturnValue(122000);
  read.mockResolvedValueOnce(html(script("newer")));
  await online();
  expect(screen.getByRole("status")).toBeVisible();
  expect(reload).not.toHaveBeenCalled();
});
it.each([
  script("old"),
  script("a") + script("b"),
  script("new").replace("/m/", "https://other.invalid/m/"),
  "<html>Login</html>",
])("ignores unchanged or unrecognized entry %s", async (body) => {
  read.mockReset().mockResolvedValueOnce(html(body));
  render(<BundleUpdateNotice reload={reload} />);
  await online();
  expect(screen.queryByRole("status")).toBeNull();
});
it("skips background checks and cancels an in-flight check on unmount", async () => {
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  read.mockReset().mockImplementation(() => new Promise(() => {}));
  const view = render(<BundleUpdateNotice reload={reload} />);
  await foreground();
  await online();
  expect(read).not.toHaveBeenCalled();
  hidden.mockReturnValue(false);
  await foreground();
  await online();
  expect(read).toHaveBeenCalledTimes(1);
  view.unmount();
  expect(read.mock.calls[0][1].signal.aborted).toBe(true);
});
