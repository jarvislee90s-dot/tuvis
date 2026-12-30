import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import RemoteSettings from "@/mobile/RemoteSettings";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import { rememberConfirmedHostId } from "@/mobile/api";

const row = {
  actionId: "act_123",
  rowRevision: "revision",
  windowLabel: "12345678",
  textSummary: "short",
  attachmentCount: 1,
};
const receipt = {
  actionId: row.actionId,
  state: "not_sent",
  reasonCode: "outbox_retracted",
  draftText: "original",
};
const response = (data: unknown) =>
  new Response(JSON.stringify(data), {
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
function setup(post: () => Promise<Response>, item = row) {
  rememberConfirmedHostId("host-a");
  const fetcher = vi.fn(async (url: string, _init?: RequestInit) => {
    if (url.includes("owned-pending")) return response({ items: [item] });
    if (url.includes("withdraw-owned")) return post();
    if (url.includes("/actions/")) return response(receipt);
    return response({});
  });
  vi.stubGlobal("fetch", fetcher);
  vi.stubGlobal(
    "confirm",
    vi.fn(() => true)
  );
  return fetcher;
}
function mount() {
  const view = render(<RemoteSettings hostId="host-a" onBack={() => {}} />);
  fireEvent.click(screen.getByTestId("oc-owned-open"));
  return view;
}
afterEach(() => {
  cleanup();
  sessionStorage.clear();
  vi.unstubAllGlobals();
});
it("retains local edits and only takes text after explicit consent", async () => {
  const fetcher = setup(async () => response(receipt));
  mount();
  const button = await screen.findByTestId("oc-owned-withdraw");
  vi.mocked(confirm).mockReturnValueOnce(false);
  fireEvent.click(button);
  expect(fetcher.mock.calls.filter(([u]) => u.includes("withdraw-owned"))).toHaveLength(0);
  fireEvent.click(button);
  const draft = (await screen.findByTestId("oc-owned-draft")) as HTMLTextAreaElement;
  expect(draft.value).toBe("original");
  const post = fetcher.mock.calls.find(([u]) => u.includes("withdraw-owned"));
  expect(JSON.parse(String(post?.[1]?.body))).toEqual({
    expectedHostId: "host-a",
    actionId: row.actionId,
    rowRevision: row.rowRevision,
    confirmAttachments: true,
  });
  fireEvent.change(draft, { target: { value: "edit" } });
  fireEvent.click(screen.getByTestId("oc-owned-open"));
  await screen.findByTestId("oc-owned-item");
  expect(draft.value).toBe("edit");
  expect((screen.getByTestId("oc-owned-withdraw") as HTMLButtonElement).disabled).toBe(true);
  expect(sessionStorage.length).toBe(0);
});
it("only reads the original action after response loss and remount", async () => {
  const fetcher = setup(async () => {
    throw Error("lost");
  });
  const view = mount();
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  await screen.findByTestId("oc-owned-verify");
  view.unmount();
  mount();
  fireEvent.click(await screen.findByTestId("oc-owned-verify"));
  await waitFor(() => expect(sessionStorage.length).toBe(0));
  expect(fetcher.mock.calls.filter(([u]) => u.endsWith("/actions/act_123"))).toHaveLength(1);
  expect(screen.queryByTestId("oc-owned-draft")).toBeNull();
  expect(fetcher.mock.calls.filter(([u]) => u.includes("withdraw-owned"))).toHaveLength(1);
});
it("discards late responses after re-pairing", async () => {
  let resolve!: (r: Response) => void;
  setup(
    () =>
      new Promise((r) => {
        resolve = r;
      })
  );
  mount();
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  await act(async () => {
    advancePairingEpoch();
    resolve(response(receipt));
  });
  expect(screen.queryByTestId("oc-owned-draft")).toBeNull();
});
it.each([
  { ...receipt, actionId: "act_wrong" },
  { ...receipt, state: "queued" },
  { ...receipt, reasonCode: "other" },
  { ...receipt, draftText: null },
])("never restores a mismatched receipt %j", async (bad) => {
  const fetcher = setup(async () => response(bad));
  mount();
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  await screen.findByTestId("oc-owned-dismiss");
  expect(screen.queryByTestId("oc-owned-draft")).toBeNull();
  fireEvent.click(screen.getByTestId("oc-owned-dismiss"));
  expect(sessionStorage.length).toBe(0);
  expect(fetcher.mock.calls.filter(([u]) => u.includes("withdraw-owned"))).toHaveLength(1);
});
it("ends an unknown wait before a fresh user withdrawal", async () => {
  let first = true;
  const fetcher = setup(async () => {
    if (first) {
      first = false;
      throw Error("lost");
    }
    return response(receipt);
  });
  const view = mount();
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  await screen.findByTestId("oc-owned-dismiss");
  view.unmount();
  mount();
  fireEvent.click(await screen.findByTestId("oc-owned-dismiss"));
  fireEvent.click(screen.getByTestId("oc-owned-open"));
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  await screen.findByTestId("oc-owned-draft");
  expect(fetcher.mock.calls.filter(([u]) => u.includes("withdraw-owned"))).toHaveLength(2);
});

it("confirms attachment-only withdrawal without creating a text draft", async () => {
  const fetcher = setup(async () => response({ ...receipt, draftText: "" }), {
    ...row,
    textSummary: "",
  });
  mount();
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  await waitFor(() => expect(screen.queryByTestId("oc-owned-item")).toBeNull());
  expect(confirm).toHaveBeenCalledTimes(1);
  expect(fetcher.mock.calls.filter(([u]) => u.includes("withdraw-owned"))).toHaveLength(1);
  expect(screen.queryByTestId("oc-owned-draft")).toBeNull();
});
it("ignores an old host receipt after the settings target changes", async () => {
  let resolve!: (r: Response) => void;
  setup(
    () =>
      new Promise((r) => {
        resolve = r;
      })
  );
  const view = mount();
  fireEvent.click(await screen.findByTestId("oc-owned-withdraw"));
  rememberConfirmedHostId("host-b");
  view.rerender(<RemoteSettings hostId="host-b" onBack={() => {}} />);
  await act(async () => resolve(response(receipt)));
  expect(screen.queryByTestId("oc-owned-draft")).toBeNull();
});
