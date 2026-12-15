import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import i18n from "@/i18n";
import zh from "@/i18n/locales/zh.json";
import en from "@/i18n/locales/en.json";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => {
  unpinZh();
});
beforeEach(() => {
  localStorage.clear();
});
afterEach(async () => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  await i18n.changeLanguage("zh");
});

function json(body: unknown) {
  return new Response(JSON.stringify(body), { status: 200 });
}

function installFetch(
  options: {
    status?: string;
    reasonCode?: string | null;
    textOnly?: boolean;
    pending?: boolean;
  } = {}
) {
  let release: ((response: Response) => void) | undefined;
  const actionId = "a1111111-1111-4111-8111-111111111111";
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/session-send-info"))
      return json({
        injectable: true,
        channels: ["desktop_uia"],
        visibility: "realtime",
        route: "desktop_uia",
        textOnly: options.textOnly,
        actionId,
        actionTicket: "synthetic-uia-ticket",
        pairingScope: "synthetic-pairing",
        hostId: "synthetic-host",
      });
    if (url.includes("/codex/action?"))
      return json({
        actionId,
        state: "settled",
        stage: "settled",
        position: null,
        receipt: {
          actionId,
          route: "desktop_uia",
          delivery: "accepted",
          reasonCode: options.reasonCode ?? null,
          turnId: null,
          envelopeId: null,
        },
      });
    if (url.includes("/session-send")) {
      const body = JSON.parse(String(init?.body));
      expect(body).toMatchObject({
        sessionId: "sess-uia-observed",
        actionId,
        actionTicket: "synthetic-uia-ticket",
        codexRoute: "desktop_uia",
      });
      if (options.pending)
        return new Promise<Response>((resolve) => {
          release = resolve;
        });
      return json({
        status: options.status ?? "desktop_uia_observed",
        route: "desktop_uia",
        actionId,
      });
    }
    if (url.includes("/session-approve-options") || url.includes("/session-question"))
      return json({ available: false, options: [], questions: [] });
    if (url.includes("/channel"))
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    return json({ items: [] });
  });
  vi.stubGlobal("fetch", fetchMock);
  return {
    fetchMock,
    resolveSend: () =>
      release?.(json({ status: "desktop_uia_observed", route: "desktop_uia", actionId })),
  };
}

async function submit() {
  render(
    <MessageComposer session={{ id: "sess-uia-observed", agentType: "codex", form: "app" }} />
  );
  const input = await screen.findByTestId("composer-input");
  await waitFor(() => expect(screen.getByTestId("composer-send")).toBeDisabled());
  fireEvent.change(input, { target: { value: "提交的正文" } });
  await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("composer-send"));
  return input;
}

describe("Codex UIA observed receipt", () => {
  it.each([
    ["zh", zh.mobile.codex.composer.desktopUia_observed],
    ["en", en.mobile.codex.composer.desktopUia_observed],
  ])(
    "POST observed displays localized %s receipt and clears submitted draft",
    async (language, copy) => {
      await i18n.changeLanguage(language);
      installFetch();
      const input = await submit();
      const receipt = await screen.findByTestId("send-receipt-desktop-uia");
      expect(receipt).toHaveAttribute("data-variant", "observed");
      expect(receipt).toHaveTextContent(copy);
      expect(input).toHaveValue("");
    }
  );

  it("preserves a new draft when the observed POST response arrives late", async () => {
    const { fetchMock, resolveSend } = installFetch({ pending: true });
    const input = await submit();
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.some(
          ([url]) =>
            String(url).includes("/session-send") && !String(url).includes("/session-send-info")
        )
      ).toBe(true)
    );
    fireEvent.change(input, { target: { value: "新的草稿" } });
    await act(async () => {
      resolveSend();
    });
    expect(await screen.findByTestId("send-receipt-desktop-uia")).toHaveAttribute(
      "data-variant",
      "observed"
    );
    expect(input).toHaveValue("新的草稿");
  });

  it.each([
    ["desktop_uia_observed", "observed"],
    [null, "delivered"],
  ])("GET accepted with reason %s renders %s", async (reasonCode, variant) => {
    const { fetchMock } = installFetch({ status: "desktop_uia_maybe_submitted", reasonCode });
    await submit();
    await screen.findByTestId("send-receipt-desktop-uia");
    fireEvent.click(screen.getByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        variant
      )
    );
    if (reasonCode)
      expect(screen.getByTestId("send-receipt-desktop-uia")).not.toHaveAttribute(
        "data-variant",
        "delivered"
      );
    expect(
      fetchMock.mock.calls.filter(([url]) => {
        const parsed = new URL(String(url), "http://localhost");
        return (
          parsed.pathname.endsWith("/codex/action") &&
          parsed.searchParams.get("action_id") === "a1111111-1111-4111-8111-111111111111"
        );
      })
    ).toHaveLength(1);
  });

  it("disables attachments and does not upload pasted files for text-only UIA", async () => {
    installFetch({ textOnly: true });
    const open = vi.spyOn(XMLHttpRequest.prototype, "open");
    render(
      <MessageComposer session={{ id: "sess-uia-observed", agentType: "codex", form: "app" }} />
    );
    const input = await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("attach-add")).toBeDisabled());
    fireEvent.paste(input, {
      clipboardData: { files: [new File(["image"], "image.png", { type: "image/png" })] },
    });
    expect(
      open.mock.calls.filter(([, url]) => String(url).includes("/session-attachment"))
    ).toHaveLength(0);
  });
});
